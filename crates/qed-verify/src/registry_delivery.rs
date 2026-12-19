//! Exact immutable dependency delivery and a run-private stock Lake seed.
//!
//! The trusted caller selects the manifest, source tree, transport and exact bytes
//! after checking entitlement and admission. This adapter checks byte identities and
//! formats only. It does not establish archive contents, check coverage or admission.
//! All input and output writers must be stopped while staging; the executor must
//! subsequently mount dependencies read-only, separately from the writable cache.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, ensure};
use qed_core::package::{
    Artifact, ArtifactRole, LakeMapping, LakeTransport, PackageVersion, PartKind,
    REGISTRY_LAYOUT_V1, SourceTree, SourceTreeEntry, artifacts::ArtifactDigest,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::package_build::{directory, empty_directory};

const MAX_PACKAGES: usize = 256;
const MAX_MODULES: usize = 8192;
const MAX_ENTRIES: usize = 131_072;
const MAX_BYTES: u64 = 2 << 30;
const MAX_FILE: u64 = 64 << 20;
const MAX_TRACE: u64 = 4 << 20;
const MAX_ARCHIVE: u64 = 16 << 20;
const MAX_METADATA: usize = 16 << 20;

pub struct SelectedDelivery<'a> {
    pub manifest_sha256: &'a str,
    pub manifest: &'a PackageVersion,
    pub source_tree: &'a SourceTree,
    pub transport_sha256: &'a str,
    pub transport: &'a LakeTransport,
    pub raw_mapping: &'a [u8],
}

/// Only an independently authorized adapter may supply these exact bytes.
/// The stager verifies the complete length and SHA-256 of every copy itself.
pub trait ArtifactSource {
    fn prepare_run(&self, work: &Path) -> anyhow::Result<()>;
    fn copy_to(&self, artifact: &ArtifactDigest, output: &mut dyn Write) -> anyhow::Result<()>;
}

/// A separate, already frozen directory of regular byte objects addressed by SHA-256.
/// The caller establishes its contents and writer exclusion. This adapter never
/// follows symlinks or shares writable file aliases with the staged run.
pub struct FrozenArtifactDirectory {
    root: PathBuf,
}

impl FrozenArtifactDirectory {
    pub fn new(root: &Path) -> anyhow::Result<Self> {
        directory(root)?;
        Ok(Self { root: root.into() })
    }
}

fn stat_identity(m: &fs::Metadata) -> (u64, u64, u64, u32, u64, i64, i64, i64, i64) {
    (
        m.dev(),
        m.ino(),
        m.len(),
        m.mode(),
        m.nlink(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    )
}

impl ArtifactSource for FrozenArtifactDirectory {
    fn prepare_run(&self, work: &Path) -> anyhow::Result<()> {
        directory(&self.root)?;
        ensure!(
            !work.starts_with(&self.root) && !self.root.starts_with(work),
            "artifact store and dependency run must be separate"
        );
        Ok(())
    }

    fn copy_to(&self, artifact: &ArtifactDigest, output: &mut dyn Write) -> anyhow::Result<()> {
        let path = self.root.join(artifact.sha256());
        let before = path.symlink_metadata()?;
        ensure!(
            before.is_file()
                && before.nlink() == 1
                && before.len() == artifact.bytes()
                && path.canonicalize()? == path,
            "frozen artifact file identity differs"
        );
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)?;
        let expected = stat_identity(&before);
        ensure!(
            stat_identity(&file.metadata()?) == expected,
            "artifact file changed before read"
        );
        let bytes = std::io::copy(&mut (&file).take(artifact.bytes() + 1), output)?;
        ensure!(
            bytes == artifact.bytes()
                && stat_identity(&file.metadata()?) == expected
                && stat_identity(&path.symlink_metadata()?) == expected,
            "artifact file changed during read"
        );
        Ok(())
    }
}

struct ExactWriter {
    file: fs::File,
    remaining: u64,
    sha: Sha256,
}

impl Write for ExactWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() as u64 > self.remaining {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "artifact exceeds expected length",
            ));
        }
        let count = self.file.write(bytes)?;
        self.remaining -= count as u64;
        self.sha.update(&bytes[..count]);
        Ok(count)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

fn new_directory(path: &Path) -> anyhow::Result<()> {
    fs::create_dir(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    directory(path)
}

fn new_file(path: &Path) -> anyhow::Result<fs::File> {
    let parent = path.parent().context("missing delivery parent")?;
    directory(parent)?;
    let file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)?;
    file.set_permissions(fs::Permissions::from_mode(0o644))?;
    Ok(file)
}

fn write_new(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    new_file(path)?.write_all(bytes)?;
    Ok(())
}

fn copy_exact(
    source: &dyn ArtifactSource,
    artifact: &ArtifactDigest,
    path: &Path,
) -> anyhow::Result<()> {
    let mut output = ExactWriter {
        file: new_file(path)?,
        remaining: artifact.bytes(),
        sha: Sha256::new(),
    };
    source.copy_to(artifact, &mut output)?;
    ensure!(
        output.remaining == 0 && hex::encode(output.sha.finalize()) == artifact.sha256(),
        "delivered artifact length or SHA-256 differs"
    );
    Ok(())
}

fn artifact_digest(file: &Artifact) -> anyhow::Result<ArtifactDigest> {
    Ok(ArtifactDigest::new(file.sha256.clone(), file.size)?)
}
fn lake_hash(file: &Artifact) -> anyhow::Result<&str> {
    file.lake_hash.as_deref().context("missing stock Lake hash")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Trace {
    synthetic: bool,
    schema_version: String,
    dep_hash: String,
    outputs: Outputs,
    #[serde(rename = "log")]
    _log: serde::de::IgnoredAny,
    #[serde(rename = "inputs")]
    _inputs: serde::de::IgnoredAny,
}
#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Outputs {
    o: Vec<String>,
    m: bool,
    i: String,
    c: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OutputRecord<'a> {
    service: Option<&'static str>,
    schema_version: &'static str,
    data: &'a Outputs,
}

#[derive(Default)]
struct Budget {
    entries: usize,
    modules: usize,
    bytes: u64,
    metadata: usize,
}
impl Budget {
    fn reserve(&mut self, bytes: u64, name: &str) -> anyhow::Result<()> {
        self.entries += 1;
        self.bytes = self
            .bytes
            .checked_add(bytes)
            .context("delivery size overflow")?;
        self.metadata = self.metadata.saturating_add(name.len().saturating_add(256));
        ensure!(
            self.entries <= MAX_ENTRIES && self.bytes <= MAX_BYTES && self.metadata <= MAX_METADATA,
            "dependency delivery exceeds its bounded run budget"
        );
        Ok(())
    }
}

struct ModuleFiles<'a> {
    olean: &'a Artifact,
    ilean: &'a Artifact,
    c: &'a Artifact,
    trace: &'a Artifact,
}

struct Validated<'a> {
    selection: &'a SelectedDelivery<'a>,
    modules: Vec<ModuleFiles<'a>>,
    mapping: LakeMapping,
    directories: BTreeSet<String>,
}

fn validate<'a>(
    selection: &'a SelectedDelivery<'a>,
    budget: &mut Budget,
) -> anyhow::Result<Validated<'a>> {
    let manifest = selection.manifest;
    budget.modules = budget
        .modules
        .checked_add(manifest.modules.len())
        .context("delivery module count overflow")?;
    ensure!(
        budget.modules <= MAX_MODULES
            && manifest.files.len() <= MAX_ENTRIES
            && selection.source_tree.entries.len() <= MAX_ENTRIES,
        "dependency delivery roster exceeds bounds"
    );
    ensure!(
        manifest.digest()? == selection.manifest_sha256
            && manifest.mount_layout.version == REGISTRY_LAYOUT_V1
            && selection.source_tree.digest()? == manifest.build.source_tree_sha256,
        "dependency manifest, source or layout identity differs"
    );
    let mapping = LakeMapping::parse(selection.raw_mapping)?;
    ensure!(
        selection
            .transport
            .digest(selection.manifest_sha256, &mapping)?
            == selection.transport_sha256
            && mapping.rows().len() == manifest.modules.len(),
        "dependency transport identity or module count differs"
    );
    let mut remaining: BTreeMap<&str, &Artifact> = manifest
        .files
        .iter()
        .map(|f| (f.path.as_str(), f))
        .collect();
    let mut directories = BTreeSet::new();
    for file in &manifest.files {
        ensure!(
            file.size <= MAX_FILE,
            "delivery artifact exceeds the file limit"
        );
        budget.reserve(file.size, &file.path)?;
        if file.role != ArtifactRole::Source {
            for (index, _) in file.path.match_indices('/') {
                let prefix = &file.path[..index];
                if directories.insert(prefix.to_string()) {
                    budget.reserve(0, prefix)?;
                }
            }
        }
    }
    // Bind the complete source descriptor, including directories missing from the
    // package file roster. Only these exact normalized non-executable files may be staged.
    for entry in &selection.source_tree.entries {
        match entry {
            SourceTreeEntry::Directory { path, .. } => {
                budget.reserve(0, path)?;
                ensure!(
                    directories.insert(path.clone()),
                    "source directory overlaps build layout"
                );
            }
            SourceTreeEntry::File {
                path,
                mode,
                bytes,
                sha256,
            } => {
                let file = remaining
                    .remove(path.as_str())
                    .context("source file absent from manifest")?;
                ensure!(
                    file.role == ArtifactRole::Source
                        && file.lake_hash.is_none()
                        && file.mode == *mode
                        && file.size == *bytes
                        && file.sha256 == *sha256,
                    "source descriptor differs from package file identity"
                );
            }
        }
    }
    let find = |path: &str| -> Option<&Artifact> {
        manifest
            .files
            .binary_search_by(|f| f.path.as_str().cmp(path))
            .ok()
            .map(|i| &manifest.files[i])
    };
    for required in ["lakefile.toml", "lake-manifest.json", "lean-toolchain"] {
        ensure!(
            find(required).is_some_and(|f| f.role == ArtifactRole::Source),
            "required dependency source file absent"
        );
    }
    let mut modules = Vec::with_capacity(manifest.modules.len());
    for module in &manifest.modules {
        let name = module.identity.module.replace('.', "/");
        let lib = format!(".lake/build/lib/lean/{name}");
        let ir = format!(".lake/build/ir/{name}");
        ensure!(
            module.parts.len() == 1
                && module.parts[0].kind == PartKind::Olean
                && module.parts[0].path == format!("{lib}.olean")
                && find(&format!("{name}.lean"))
                    .is_some_and(|f| f.role == ArtifactRole::Source
                        && f.sha256 == module.identity.source_sha256),
            "dependency module is outside the ordinary source/part profile"
        );
        let mut take = |path: String, role| -> anyhow::Result<&Artifact> {
            let f = remaining
                .remove(path.as_str())
                .context("dependency module file absent")?;
            ensure!(f.role == role, "dependency file role differs");
            Ok(f)
        };
        let olean = take(format!("{lib}.olean"), ArtifactRole::Module)?;
        let ilean = take(format!("{lib}.ilean"), ArtifactRole::Lake)?;
        let c = take(format!("{ir}.c"), ArtifactRole::Lake)?;
        let trace = take(format!("{lib}.trace"), ArtifactRole::Lake)?;
        ensure!(trace.size <= MAX_TRACE, "dependency trace exceeds bounds");
        // Account independently for the seed copies and generated files. Include
        // their maximum fixed metadata before starting filesystem delivery.
        for f in [olean, ilean, c] {
            budget.reserve(f.size, &f.path)?;
            budget.reserve(16, &f.path)?;
        }
        budget.reserve(1024, &module.identity.module)?;
        modules.push(ModuleFiles {
            olean,
            ilean,
            c,
            trace,
        });
    }
    ensure!(remaining.is_empty(), "unassigned dependency file");
    for archive in &selection.transport.archives {
        ensure!(
            archive.bytes <= MAX_ARCHIVE,
            "dependency archive exceeds the file limit"
        );
        budget.reserve(archive.bytes, &archive.lake_hash)?;
    }
    Ok(Validated {
        selection,
        modules,
        mapping,
        directories,
    })
}

/// Create only the exact selected dependency tree and fresh private cache. The
/// caller freezes every writer before this call and must keep the dependency mount
/// read-only thereafter. A failure consumes the private run; no partial stage
/// is authorized for a build. No archive is unpacked by this adapter.
pub fn stage(
    work: &Path,
    selected: &[SelectedDelivery<'_>],
    source: &dyn ArtifactSource,
) -> anyhow::Result<()> {
    directory(work)?;
    ensure!(
        selected.len() <= MAX_PACKAGES,
        "too many dependency packages"
    );
    source.prepare_run(work)?;
    let dependencies = work.join("dependencies");
    let cache = work.join("lake-cache");
    empty_directory(&dependencies)?;
    empty_directory(&cache)?;
    let mut budget = Budget::default();
    budget.reserve(0, "artifacts")?;
    budget.reserve(0, "outputs")?;
    let mut packages = BTreeSet::new();
    let mut digests = BTreeSet::new();
    let mut validated = Vec::with_capacity(selected.len());
    for selection in selected {
        ensure!(
            packages.insert(selection.manifest.build.package.as_str())
                && digests.insert(selection.manifest_sha256),
            "duplicate dependency package or manifest"
        );
        budget.reserve(0, selection.manifest_sha256)?;
        budget.reserve(0, &selection.manifest.build.package)?;
        validated.push(validate(selection, &mut budget)?);
    }
    if selected.is_empty() {
        return Ok(());
    }
    new_directory(&cache.join("artifacts"))?;
    new_directory(&cache.join("outputs"))?;
    let mut seeded = BTreeMap::new();
    for v in validated {
        let selection = v.selection;
        let dest = dependencies.join(selection.manifest_sha256);
        new_directory(&dest)?;
        // Paths are sorted, so each directory's exact parent exists first.
        for path in &v.directories {
            new_directory(&dest.join(path))?;
        }
        for file in &selection.manifest.files {
            copy_exact(source, &artifact_digest(file)?, &dest.join(&file.path))?;
        }
        let mut rows: BTreeSet<_> = v
            .mapping
            .rows()
            .iter()
            .map(|row| row.input_hash.as_str())
            .collect();
        let output_dir = cache
            .join("outputs")
            .join(&selection.manifest.build.package);
        new_directory(&output_dir)?;
        for files in v.modules {
            let raw = crate::lake_capture::read_frozen_report(
                &dest.join(&files.trace.path),
                &dest,
                MAX_TRACE,
            )?;
            ensure!(
                raw.len() as u64 == files.trace.size
                    && qed_core::sha256_hex(&raw) == files.trace.sha256,
                "staged trace no longer matches the package identity"
            );
            let trace: Trace =
                serde_json::from_slice(&raw).context("dependency producer trace format")?;
            let expected = Outputs {
                o: vec![format!("{}.olean", lake_hash(files.olean)?)],
                m: false,
                i: format!("{}.ilean", lake_hash(files.ilean)?),
                c: format!("{}.c", lake_hash(files.c)?),
            };
            ensure!(
                !trace.synthetic
                    && trace.schema_version == "2025-09-10"
                    && trace.outputs == expected
                    && rows.remove(trace.dep_hash.as_str()),
                "dependency trace differs from measured Lake hashes or mapping row"
            );
            for (file, name) in [
                (files.olean, &expected.o[0]),
                (files.ilean, &expected.i),
                (files.c, &expected.c),
            ] {
                write_new(
                    &dest.join(format!("{}.hash", file.path)),
                    lake_hash(file)?.as_bytes(),
                )?;
                seed(&cache, name, artifact_digest(file)?, source, &mut seeded)?;
            }
            let record = serde_json::to_vec(&OutputRecord {
                service: None,
                schema_version: "2026-02-25",
                data: &expected,
            })?;
            write_new(
                &output_dir.join(format!("{}.json", trace.dep_hash)),
                &record,
            )?;
        }
        ensure!(rows.is_empty(), "unassigned dependency mapping row");
        for archive in &selection.transport.archives {
            seed(
                &cache,
                &format!("{}.ltar", archive.lake_hash),
                ArtifactDigest::new(archive.sha256.clone(), archive.bytes)?,
                source,
                &mut seeded,
            )?;
        }
    }
    Ok(())
}

fn seed(
    cache: &Path,
    name: &str,
    digest: ArtifactDigest,
    source: &dyn ArtifactSource,
    seeded: &mut BTreeMap<String, ArtifactDigest>,
) -> anyhow::Result<()> {
    if let Some(prior) = seeded.get(name) {
        ensure!(
            *prior == digest,
            "Lake cache name identifies different artifact bytes"
        );
        return Ok(());
    }
    copy_exact(source, &digest, &cache.join("artifacts").join(name))?;
    seeded.insert(name.into(), digest);
    Ok(())
}
