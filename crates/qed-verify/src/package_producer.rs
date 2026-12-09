//! Held assembly for one frozen ordinary package output. The source is immutable throughout
//! the build; stop all producer writers before capture, independent observation and native hashing.
//! The caller separately establishes source and toolchain identity, root ownership and actual
//! frozen sandbox readback. These identities do not establish proof checking or admission.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, ensure};
use qed_core::package::{
    Artifact, ArtifactRole, BuildInputs, ClosurePlan, DEPENDENT_VIEW_SCHEMA, ImportOrigin, Layout,
    ModuleRecord, PACKAGE_VERSION_SCHEMA, PackageVersion, PartKind, Scope, SourceTree,
    SourceTreeEntry,
};
use serde::Deserialize;

use crate::{
    import_observation::LEAN_PIN,
    lake_capture::{CapturedLakeTransport, MeasuredFile, MeasuredLakeBuild, read_frozen_report},
    local::{Command, Outcome, Stage},
    package_build::{directory, empty_directory},
    package_view::OrdinaryModuleProjection,
};

/// The trusted runner writes these code-owned bytes outside the producer project and invokes
/// the pinned Lean with only its standard library on LEAN_PATH, read-only project input,
/// and the exact `stock_hash_request`. This source must not be supplied by the package.
pub const STOCK_HASH_HELPER: &str = include_str!("../lean/LakeFileHash.lean");
const HASH_SCHEMA: &str = "qed.lake-binary-file-hash/v1";
const VIEW_SCHEMA: &str = "qed.ordinary-package-import-view/v1";
const MAX_HASH_METADATA: usize = 64 << 20;
const MAX_VIEW_BYTES: usize = 32 << 20;
const MAX_ALL_VIEWS: usize = 512 << 20;

/// The exact sorted relative paths derived from the frozen measurement, never from a candidate
/// report. The trusted runner passes these JSON bytes as the helper's explicit file list.
pub fn stock_hash_request(measured: &MeasuredLakeBuild) -> anyhow::Result<Vec<u8>> {
    let files = measured.files()?;
    let paths: Vec<_> = files.keys().copied().collect();
    let raw = serde_json::to_vec(&paths)?;
    ensure!(
        !files.is_empty() && raw.len() <= MAX_HASH_METADATA,
        "producer hash request exceeds bounds"
    );
    Ok(raw)
}

/// A separate read-only pinned Lean invocation for the exact measured producer file list.
/// Use the trusted executor and require successful terminal readback before binding its output.
#[derive(Debug)]
pub struct StockHashPlan {
    command: Command,
    output_root: PathBuf,
    project: PathBuf,
    files_sha256: String,
}

impl StockHashPlan {
    pub fn prepare(
        work: &Path,
        project: &Path,
        toolchain: &Path,
        measured: &MeasuredLakeBuild,
    ) -> anyhow::Result<Self> {
        empty_directory(work)?;
        directory(project)?;
        directory(toolchain)?;
        for (a, b) in [(work, project), (work, toolchain), (project, toolchain)] {
            ensure!(
                !a.starts_with(b) && !b.starts_with(a),
                "Lake hash step requires separate trusted roots"
            );
        }
        measured.verify_files(project)?;
        let lean = toolchain.join("bin/lean");
        ensure!(
            lean.symlink_metadata()?.is_file() && lean.canonicalize()? == lean,
            "selected Lean executable is not a canonical regular file"
        );
        let lib = toolchain.join("lib/lean");
        directory(&lib)?;
        let input = work.join("input");
        let output = work.join("output");
        let scratch = work.join("scratch");
        for path in [&input, &output, &scratch] {
            fs::create_dir(path)?;
        }
        let script = input.join("LakeFileHash.lean");
        let request = input.join("paths.json");
        fs::write(&script, STOCK_HASH_HELPER)?;
        fs::write(&request, stock_hash_request(measured)?)?;
        let text = |p: &Path| -> anyhow::Result<String> {
            Ok(p.to_str().context("non-UTF-8 Lake hash step path")?.into())
        };
        let command = Command {
            argv: vec![
                text(&lean)?,
                "--run".into(),
                text(&script)?,
                text(project)?,
                text(&request)?,
            ],
            env: vec![
                (
                    "PATH".into(),
                    format!("{}/bin:/usr/bin:/bin", text(toolchain)?),
                ),
                ("LEAN_SYSROOT".into(), text(toolchain)?),
                ("LEAN_PATH".into(), text(&lib)?),
                ("LEAN_ABORT_ON_PANIC".into(), "1".into()),
                ("HOME".into(), text(&scratch)?),
                ("TMPDIR".into(), text(&scratch)?),
                ("LC_ALL".into(), "C.UTF-8".into()),
            ],
            cwd: input.clone(),
            ro: vec![input, project.to_path_buf(), toolchain.to_path_buf()],
            rw: vec![output.clone()],
            scratch: vec![scratch],
            stdout_to: Some(output.join("hashes.json")),
            timeout: Duration::from_secs(120),
            max_file_bytes: MAX_HASH_METADATA as u64,
            network: false,
            stage: Stage::Replay,
            strict_dependency_readback: true,
            ..Command::default()
        };
        Ok(Self {
            command,
            output_root: output,
            project: project.to_path_buf(),
            files_sha256: qed_core::canonical::sha256_of_serializable(&measured.files()?)?,
        })
    }
    pub fn command(&self) -> &Command {
        &self.command
    }
    pub fn finish(
        self,
        outcome: &Outcome,
        measured: &MeasuredLakeBuild,
    ) -> anyhow::Result<StockLakeHashes> {
        ensure!(
            outcome.ok()
                && outcome.signal.is_none()
                && outcome.out_of_memory.is_none()
                && outcome.sandbox_error.is_none()
                && !outcome.log_transport_interrupted,
            "stock Lake hash step did not finish successfully"
        );
        ensure!(
            self.files_sha256 == qed_core::canonical::sha256_of_serializable(&measured.files()?)?,
            "stock Lake hash step has a different producer measurement"
        );
        let raw = read_frozen_report(
            &self.output_root.join("hashes.json"),
            &self.output_root,
            MAX_HASH_METADATA as u64,
        )?;
        bind_stock_hashes(&self.project, measured, &raw)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HashReport {
    schema: String,
    lean_githash: String,
    files: Vec<HashRow>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HashRow {
    path: String,
    bytes: u64,
    lake_hash: String,
}

/// Opaque association of an independently observed stock Lake hash to the exact file SHA-256
/// and length. A 64-bit hash is only a cache index, not the byte identity.
#[derive(Debug)]
pub struct StockLakeHashes(BTreeMap<String, (MeasuredFile, String)>);

/// Bind the successful output of the trusted pinned helper. Its stdout must be captured from
/// that invocation over the same frozen project, never from build logs, a package-owned trace,
/// a sidecar or user JSON. The caller must check its exit and the isolation/transfer outcome.
/// Independently re-hash every producer file to confirm the earlier byte measurement.
pub fn bind_stock_hashes(
    project: &Path,
    measured: &MeasuredLakeBuild,
    raw: &[u8],
) -> anyhow::Result<StockLakeHashes> {
    ensure!(
        raw.len() <= MAX_HASH_METADATA,
        "producer native hash report exceeds bounds"
    );
    let report: HashReport = serde_json::from_slice(raw)?;
    let files = measured.files()?;
    ensure!(
        report.schema == HASH_SCHEMA
            && report.lean_githash == LEAN_PIN
            && report.files.len() == files.len(),
        "producer native hash report profile or count differs"
    );
    let mut hashes = BTreeMap::new();
    for (row, (path, file)) in report.files.into_iter().zip(files) {
        ensure!(
            row.path == path
                && row.bytes == file.bytes
                && row.lake_hash.len() == 16
                && row
                    .lake_hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "producer native hash file identity differs"
        );
        hashes.insert(row.path, (file.clone(), row.lake_hash));
    }
    measured.verify_files(project)?;
    Ok(StockLakeHashes(hashes))
}

#[derive(Debug)]
pub struct AssembledPackage {
    pub manifest_sha256: String,
    pub manifest: PackageVersion,
    pub capture: CapturedLakeTransport,
    /// The complete canonical measurements referred to by the module records. Retain these
    /// with the source tree and manifest; they are neither check results nor archive members.
    pub normalized_views: BTreeMap<String, Vec<u8>>,
}

#[derive(Deserialize)]
struct ViewIdentity {
    schema: String,
    target: String,
    toolchain_manifest_sha256: String,
    roots: Vec<ImportOrigin>,
}

/// Assemble the pure-Lean ordinary profile. The `source` descriptor was independently measured
/// before adding `.lake` scaffolding. Each projection comes from an independent bound observer
/// invocation. All own modules have one root-relative `<module>.lean` source. One selected
/// dependency root at most is supported by the pinned observer; no declared external inputs.
/// All regular source files are included; executable or unsupported source output paths fail
/// the current manifest profile. No archive is included among mounted files.
pub fn assemble(
    build: BuildInputs,
    source: &SourceTree,
    layout: Layout,
    projections: Vec<OrdinaryModuleProjection>,
    measured: MeasuredLakeBuild,
    hashes: StockLakeHashes,
) -> anyhow::Result<AssembledPackage> {
    let deps = build
        .dependency_edges
        .iter()
        .map(|e| e.manifest_sha256.clone())
        .collect::<Vec<_>>();
    ensure!(
        deps.len() <= 1,
        "legacy producer requires at most one dependency root"
    );
    assemble_profile(
        build,
        source,
        layout,
        projections,
        measured,
        hashes,
        &deps,
        false,
    )
}

/// Assemble only the submitted package's own artifacts and module views, retaining the
/// exact flattened dependency root order. The checked closure plan must name exactly the
/// selected descriptors in the independently validated source lock.
#[allow(clippy::too_many_arguments)]
pub fn assemble_dependent(
    build: BuildInputs,
    source: &SourceTree,
    layout: Layout,
    projections: Vec<OrdinaryModuleProjection>,
    measured: MeasuredLakeBuild,
    hashes: StockLakeHashes,
    closure: &ClosurePlan,
    selected: &[&PackageVersion],
) -> anyhow::Result<AssembledPackage> {
    let r = closure.request();
    ensure!(
        r.scope == Scope::Public
            && r.toolchain_manifest_sha256 == build.toolchain_manifest_sha256
            && r.build_profile_sha256 == build.build_profile_sha256
            && r.platform == build.platform
            && r.layout_version == layout.version
            && r.dependencies == build.dependency_edges
            && !build.dependency_edges.is_empty()
            && (1..=crate::import_observation::MAX_PACKAGE_DEPENDENCIES).contains(&selected.len())
            && selected.len() == closure.packages().len(),
        "dependent producer closure differs from exact build"
    );
    let mut unique = std::collections::BTreeSet::new();
    let mut deps = Vec::with_capacity(selected.len());
    for m in selected {
        let digest = m.digest()?;
        ensure!(
            unique.insert(digest.clone())
                && closure
                    .packages()
                    .iter()
                    .any(|p| p.manifest_sha256() == digest && p.build_key() == m.build_key),
            "dependent producer root differs from exact closure manifest"
        );
        deps.push(digest);
    }
    assemble_profile(
        build,
        source,
        layout,
        projections,
        measured,
        hashes,
        &deps,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn assemble_profile(
    build: BuildInputs,
    source: &SourceTree,
    layout: Layout,
    projections: Vec<OrdinaryModuleProjection>,
    measured: MeasuredLakeBuild,
    hashes: StockLakeHashes,
    expected_deps: &[String],
    dependent: bool,
) -> anyhow::Result<AssembledPackage> {
    ensure!(
        source.digest()? == build.source_tree_sha256
            && layout.version == "registry-v1"
            && build.declared_inputs.is_empty(),
        "producer source, layout or build profile differs"
    );
    ensure!(
        projections.len() == measured.modules().len(),
        "producer observed module count differs from captured module count"
    );
    ensure!(
        build
            .dependency_edges
            .iter()
            .all(|edge| edge.role == "lean" && edge.options.is_empty()),
        "unsupported producer dependency edge"
    );
    let captured: BTreeMap<_, _> = measured
        .modules()
        .iter()
        .map(|m| (m.module.as_str(), m))
        .collect();
    let mut files = BTreeMap::new();
    for entry in &source.entries {
        if let SourceTreeEntry::File {
            path,
            mode,
            bytes,
            sha256,
        } = entry
        {
            ensure!(
                *mode == 0o644,
                "executable source file is outside the producer output profile: {path}"
            );
            files.insert(
                path.clone(),
                Artifact {
                    path: path.clone(),
                    mode: *mode,
                    sha256: sha256.clone(),
                    size: *bytes,
                    lake_hash: None,
                    role: ArtifactRole::Source,
                },
            );
        }
    }
    let mut normalized_views = BTreeMap::new();
    let mut modules = Vec::<ModuleRecord>::new();
    let mut total_views = 0usize;
    for projection in projections {
        let (record, normalized_view) = projection.into_parts();
        let id = &record.identity;
        let own = captured
            .get(id.module.as_str())
            .context("observed module not in complete producer capture")?;
        let source_path = format!("{}.lean", id.module.replace('.', "/"));
        ensure!(
            files
                .get(&source_path)
                .is_some_and(|f| f.sha256 == id.source_sha256)
                && id.toolchain_manifest_sha256 == build.toolchain_manifest_sha256
                && record.parts.len() == 1
                && own.parts.len() == 1
                && record.parts[0].kind == PartKind::Olean
                && own.parts[0].kind == PartKind::Olean
                && record.parts[0].path == own.parts[0].file.path
                && record.parts[0].sha256 == own.parts[0].file.sha256,
            "producer ordinary source or target part identity differs"
        );
        total_views = total_views.saturating_add(normalized_view.len());
        ensure!(
            normalized_view.len() <= MAX_VIEW_BYTES
                && total_views <= MAX_ALL_VIEWS
                && qed_core::sha256_hex(&normalized_view) == id.closure_sha256,
            "producer normalized view differs or exceeds bounds"
        );
        let view: ViewIdentity = serde_json::from_slice(&normalized_view)?;
        let dependency_roots: Vec<_> = view
            .roots
            .iter()
            .filter_map(|r| match r {
                ImportOrigin::Package { manifest_sha256 } => Some(manifest_sha256.as_str()),
                _ => None,
            })
            .collect();
        ensure!(
            view.schema
                == (if dependent {
                    DEPENDENT_VIEW_SCHEMA
                } else {
                    VIEW_SCHEMA
                })
                && view.target == id.module
                && view.toolchain_manifest_sha256 == build.toolchain_manifest_sha256
                && view.roots.len() == 2 + expected_deps.len()
                && view
                    .roots
                    .iter()
                    .filter(|r| **r == ImportOrigin::Local)
                    .count()
                    == 1
                && view
                    .roots
                    .iter()
                    .filter(|r| **r == ImportOrigin::Toolchain)
                    .count()
                    == 1
                && dependency_roots
                    .into_iter()
                    .eq(expected_deps.iter().map(String::as_str))
                && (!dependent
                    || (view.roots[0] == ImportOrigin::Toolchain
                        && view.roots[1] == ImportOrigin::Local)),
            "producer normalized view root bindings differ from selected build inputs"
        );
        for import in &record.imports {
            if let ImportOrigin::Package { manifest_sha256 } = &import.origin {
                ensure!(
                    expected_deps.contains(manifest_sha256),
                    "producer module import has a different selected dependency"
                );
            }
        }
        ensure!(
            normalized_views
                .insert(id.module.clone(), normalized_view)
                .is_none(),
            "repeated producer module projection"
        );
        modules.push(record);
    }
    modules.sort_by(|a, b| a.identity.module.cmp(&b.identity.module));
    let mut native = hashes.0;
    for module in measured.modules() {
        for (file, role) in module
            .parts
            .iter()
            .map(|p| (&p.file, ArtifactRole::Module))
            .chain(
                module
                    .transport_files
                    .iter()
                    .map(|f| (f, ArtifactRole::Lake)),
            )
        {
            let (bound, lake_hash) = native
                .remove(&file.path)
                .context("producer file has no independently bound Lake hash")?;
            ensure!(
                bound == *file,
                "producer file differs from native hash binding"
            );
            ensure!(
                files
                    .insert(
                        file.path.clone(),
                        Artifact {
                            path: file.path.clone(),
                            mode: 0o644,
                            sha256: file.sha256.clone(),
                            size: file.bytes,
                            lake_hash: Some(lake_hash),
                            role
                        }
                    )
                    .is_none(),
                "repeated source and producer file path"
            );
        }
    }
    ensure!(native.is_empty(), "unused native file hash binding");
    let manifest = PackageVersion {
        schema: PACKAGE_VERSION_SCHEMA.into(),
        build_key: build.key()?,
        build,
        mount_layout: layout,
        files: files.into_values().collect(),
        modules,
    };
    let manifest_sha256 = manifest.digest()?;
    let capture = measured.bind_transport(&manifest_sha256)?;
    Ok(AssembledPackage {
        manifest_sha256,
        manifest,
        capture,
        normalized_views,
    })
}
