//! Validate the exact sealed producer identities before entering the database transaction.
use super::{AdmissionInput, PendingCaptureInput, PublicPackageAdmission};
mod lineage;
use crate::{
    attestation::Subject,
    canonical,
    module::is_sha256,
    package::{
        ArchiveReadback, ArtifactRole, DEPENDENT_COVERAGE_SCHEMA, LakeMapping,
        REGISTRY_DEPENDENT_MODCHECK, REGISTRY_LAYOUT_V1, RegistryDependencyEvidence,
        RegistryDependentCoverage, SourceTreeEntry, artifacts::ArtifactDigest,
        sealed_strict_execution,
    },
    project::{ProjectClaim, RepoId},
    run::{RunResult, StepKind, StepRecord, StepVerdict},
    sha256_hex,
};
use anyhow::{Context as _, ensure};
use lineage::{validate_dependent_lineage, validate_dependent_view};
use serde::Deserialize;
use serde_json::Value;
use sqlx::FromRow;
use std::collections::BTreeMap;
use uuid::Uuid;

const MAX_FILES: usize = 8192;
const MAX_MODULES: usize = 16;
const MAX_VIEW_BYTES: usize = 32 << 20;
const MAX_VIEWS_BYTES: usize = 512 << 20;
const MAX_COVERAGE_BYTES: usize = 8 << 20;
const MAX_ARCHIVE_BYTES: u64 = 16 << 20;

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub(super) struct VersionRow {
    pub(super) manifest_bytes: i64,
    pub(super) build_key: String,
    pub(super) source_tree_sha256: String,
    pub(super) source_tree_bytes: i64,
    pub(super) toolchain_manifest_sha256: String,
    pub(super) toolchain_manifest_bytes: i64,
    pub(super) build_profile_sha256: String,
    pub(super) build_profile_bytes: i64,
    pub(super) project_key: String,
    pub(super) commit: String,
    pub(super) toolchain: String,
    pub(super) source_lock_sha256: String,
    pub(super) file_count: i32,
    pub(super) view_count: i32,
}
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub(super) struct TransportRow {
    pub(super) transport_bytes: i64,
    pub(super) mapping_sha256: String,
    pub(super) mapping_bytes: i64,
    pub(super) archive_count: i32,
}
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub(super) struct AdmissionRow {
    pub(super) manifest_sha256: String,
    pub(super) transport_sha256: String,
    pub(super) run_id: Uuid,
    pub(super) attestation_sha256: String,
    pub(super) log_entry_seq: i64,
    pub(super) log_entry_sha256: String,
    pub(super) signed_head_seq: i64,
    pub(super) signed_head_sha256: String,
    pub(super) signing_key_sha256: String,
    pub(super) head_key_id: String,
    pub(super) head_signature: String,
    pub(super) coverage_sha256: String,
    pub(super) coverage_bytes: i64,
    pub(super) root_olean_sha256: String,
    pub(super) root_olean_bytes: i64,
    pub(super) closure_sha256: String,
    pub(super) spdx_id: String,
    pub(super) source_policy_sha256: String,
    pub(super) source_review_sha256: String,
    pub(super) dependency_count: i32,
}
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub(super) struct Link {
    pub(super) name: String,
    pub(super) sha256: String,
    pub(super) bytes: i64,
}
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub(super) struct ArchiveLink {
    pub(super) input_hash: String,
    pub(super) lake_hash: String,
    pub(super) sha256: String,
    pub(super) bytes: i64,
}
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub(super) struct CoverageLink {
    pub(super) observer: String,
    pub(super) target: String,
    pub(super) sha256: String,
    pub(super) bytes: i64,
}

pub(super) struct Validated {
    pub(super) record: PublicPackageAdmission,
    pub(super) version: VersionRow,
    pub(super) transport: TransportRow,
    pub(super) admission: AdmissionRow,
    pub(super) files: Vec<Link>,
    pub(super) views: Vec<Link>,
    pub(super) archives: Vec<ArchiveLink>,
    pub(super) coverage_views: Vec<CoverageLink>,
    pub(super) selection: BTreeMap<String, i64>,
    pub(super) dependencies: Vec<RegistryDependencyEvidence>,
}

/// Identity of the complete captured object set, independent of signed log inclusion.
#[derive(Debug)]
pub(super) struct CaptureRecord {
    pub(super) verification_id: Uuid,
    pub(super) run_id: Uuid,
    pub(super) attestation_sha256: String,
    pub(super) manifest_sha256: String,
    pub(super) transport_sha256: String,
    pub(super) coverage_sha256: String,
    pub(super) coverage_bytes: i64,
    pub(super) root_olean_sha256: String,
    pub(super) root_olean_bytes: i64,
    pub(super) closure_sha256: String,
    pub(super) repository: String,
    pub(super) subdirectory: String,
    pub(super) spdx_id: String,
    pub(super) source_policy_sha256: String,
    pub(super) source_review_sha256: String,
}

pub(super) struct ValidatedCapture {
    pub(super) record: CaptureRecord,
    pub(super) version: VersionRow,
    pub(super) transport: TransportRow,
    pub(super) files: Vec<Link>,
    pub(super) views: Vec<Link>,
    pub(super) archives: Vec<ArchiveLink>,
    pub(super) coverage_views: Vec<CoverageLink>,
    pub(super) selection: BTreeMap<String, i64>,
    pub(super) dependencies: Vec<RegistryDependencyEvidence>,
}

fn step<'a>(steps: &'a [StepRecord], name: &str) -> anyhow::Result<(usize, &'a StepRecord)> {
    let mut matches = steps.iter().enumerate().filter(|(_, s)| s.name == name);
    let result = matches
        .next()
        .context("required sealed package step missing")?;
    ensure!(matches.next().is_none(), "ambiguous sealed package step");
    Ok(result)
}
fn output<'a>(step: &'a StepRecord, key: &str) -> anyhow::Result<&'a str> {
    let value = step
        .outputs
        .get(key)
        .and_then(Value::as_str)
        .context("required sealed package output missing")?;
    ensure!(is_sha256(value), "invalid sealed package output digest");
    Ok(value)
}
fn logical_digest(raw: &[u8]) -> anyhow::Result<ArtifactDigest> {
    Ok(ArtifactDigest::new(sha256_hex(raw), raw.len() as u64)?)
}
fn add_selection(
    selection: &mut BTreeMap<String, i64>,
    sha: &str,
    bytes: u64,
) -> anyhow::Result<()> {
    let digest = ArtifactDigest::new(sha.into(), bytes)?;
    let size = digest.bytes() as i64;
    ensure!(
        selection
            .insert(digest.sha256().into(), size)
            .is_none_or(|old| old == size),
        "conflicting artifact lengths"
    );
    Ok(())
}
#[derive(Deserialize)]
struct CoverageIdentity {
    schema: String,
    package_manifest_sha256: String,
    lake_transport_sha256: String,
    build_key: String,
    source_lock_sha256: String,
    toolchain_manifest_sha256: String,
    build_profile_sha256: String,
    run_id: String,
    image: String,
    preceding_step_sha256: Vec<String>,
    root_olean_sha256: String,
    root_olean_bytes: u64,
    views: Vec<CoverageViewIdentity>,
    axioms: CoverageAxiomIdentity,
    archive_readback: ArchiveReadback,
    dependent: Option<RegistryDependentCoverage>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CoverageViewIdentity {
    target: String,
    mode: String,
    observer: String,
    step: u32,
    file: CoverageFileIdentity,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CoverageFileIdentity {
    path: String,
    sha256: String,
    bytes: u64,
}
#[derive(Deserialize)]
struct CoverageAxiomIdentity {
    export_sha256: String,
    modules: Vec<CoverageAxiomModule>,
}
#[derive(Deserialize)]
struct CoverageAxiomModule {
    module: String,
    declarations: Option<Vec<CoverageDeclaration>>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CoverageDeclaration {
    name: String,
    kind: String,
    type_sha256: String,
    statement_sha256: String,
    value_sha256: Option<String>,
    local_sha256: String,
    axioms: Vec<String>,
}
impl CoverageAxiomIdentity {
    fn validate_dependent(&self) -> anyhow::Result<()> {
        let mut names = std::collections::BTreeSet::new();
        for module in &self.modules {
            let declarations = module
                .declarations
                .as_ref()
                .context("dependent module declaration evidence missing")?;
            for d in declarations {
                ensure!(
                    !d.name.is_empty()
                        && d.name.len() <= 512
                        && names.len() < 4096
                        && names.insert(d.name.as_str())
                        && matches!(
                            d.kind.as_str(),
                            "def"
                                | "theorem"
                                | "opaque"
                                | "quot"
                                | "inductive"
                                | "constructor"
                                | "recursor"
                        )
                        && [
                            d.type_sha256.as_str(),
                            d.statement_sha256.as_str(),
                            d.local_sha256.as_str()
                        ]
                        .into_iter()
                        .all(is_sha256)
                        && d.value_sha256.as_deref().is_none_or(is_sha256)
                        && (!matches!(d.kind.as_str(), "def" | "theorem" | "opaque")
                            || d.value_sha256.is_some())
                        && d.axioms.iter().all(|a| matches!(
                            a.as_str(),
                            "propext" | "Classical.choice" | "Quot.sound"
                        )),
                    "dependent declaration axiom evidence differs"
                );
            }
        }
        Ok(())
    }
}

pub(super) fn validate_capture(input: PendingCaptureInput<'_>) -> anyhow::Result<ValidatedCapture> {
    let PendingCaptureInput {
        verification_id,
        attestation: att,
        version,
        source_tree,
        toolchain_manifest,
        build_profile,
        transport,
        raw_mapping,
        coverage,
        module_views,
        dependent,
        entitlement,
    } = input;
    ensure!(
        !verification_id.is_nil()
            && att.steps.len() <= 64
            && att.check_seal()
            && att.claim.result == RunResult::Pass
            && !att.claim.conditional
            && att.research_dependency.is_none()
            && att.run.runner == "qed"
            && att.run.operated_by == "qed",
        "package capture requires exact ordinary sealed passing project evidence"
    );
    let Subject::Project(subject) = &att.subject else {
        anyhow::bail!("package admission requires a repository project")
    };
    let repo = RepoId::parse(&subject.repo)?;
    let project_key = ProjectClaim::repository_at(&subject.repo, subject.path.as_deref())?
        .key()
        .context("repository project key missing")?
        .to_owned();
    ensure!(
        subject.repo.starts_with("https://")
            && repo.key() == version.build.repository
            && subject.commit == version.build.commit
            && subject.path.as_deref().unwrap_or_default() == version.build.subdirectory
            && subject.toolchain_file == att.environment.toolchain
            && subject.toolchain_file == "leanprover/lean4:v4.33.1"
            && att.environment.lean_githash == "819816b2e0a3bf405af45ae5c7af2491d8f5bee6"
            && att.environment.kernel_profile == "v4.33-fresh+v4.36-advisory"
            && subject.comparators.is_empty()
            && att.environment.packages.is_empty(),
        "sealed package subject or toolchain differs from build inputs"
    );
    ensure!(
        (version.build.dependency_edges.is_empty() == dependent.is_none())
            && version.build.declared_inputs.is_empty()
            && version.mount_layout.version == REGISTRY_LAYOUT_V1
            && !version.modules.is_empty()
            && version.modules.len() <= MAX_MODULES
            && version.files.len() <= MAX_FILES
            && version.modules.iter().all(|m| m.parts.len() == 1),
        "unsupported public package admission profile"
    );
    ensure!(
        entitlement.repository == version.build.repository
            && entitlement.commit == version.build.commit
            && entitlement.subdirectory == version.build.subdirectory
            && entitlement.source_tree_sha256 == version.build.source_tree_sha256
            && is_sha256(entitlement.policy_sha256)
            && is_sha256(entitlement.review_evidence_sha256),
        "reviewed source entitlement differs from exact package source"
    );
    let manifest_bytes = version.canonical_bytes()?;
    let manifest = logical_digest(&manifest_bytes)?;
    let tree = logical_digest(&source_tree.canonical_bytes()?)?;
    let toolchain = logical_digest(&toolchain_manifest.canonical_bytes()?)?;
    let build_profile_artifact = logical_digest(&build_profile.canonical_bytes()?)?;
    ensure!(
        toolchain.sha256() == version.build.toolchain_manifest_sha256
            && build_profile_artifact.sha256() == version.build.build_profile_sha256
            && toolchain_manifest.release() == subject.toolchain_file
            && build_profile.release() == subject.toolchain_file
            && toolchain_manifest.platform() == &version.build.platform,
        "exact selected toolchain or build profile identity differs"
    );
    ensure!(
        tree.sha256() == version.build.source_tree_sha256,
        "package source tree differs from build inputs"
    );
    // Source directory entries live in the tree descriptor. Every regular source file must
    // exactly match its manifest artifact, including modes, and none may be silently omitted.
    let files: BTreeMap<_, _> = version.files.iter().map(|f| (f.path.as_str(), f)).collect();
    let mut source_files = 0;
    for entry in &source_tree.entries {
        if let SourceTreeEntry::File {
            path,
            mode,
            bytes,
            sha256,
        } = entry
        {
            source_files += 1;
            ensure!(
                files
                    .get(path.as_str())
                    .is_some_and(|f| f.role == ArtifactRole::Source
                        && f.mode == *mode
                        && f.size == *bytes
                        && f.sha256 == *sha256),
                "package source file differs from frozen source tree"
            );
        }
    }
    ensure!(
        source_files
            == version
                .files
                .iter()
                .filter(|f| f.role == ArtifactRole::Source)
                .count(),
        "package source file listing differs"
    );
    let lock = files
        .get("lake-manifest.json")
        .context("package source lock missing")?;
    ensure!(
        lock.role == ArtifactRole::Source && lock.sha256 == subject.manifest_sha256,
        "package source lock differs from sealed subject"
    );
    let mapping = LakeMapping::parse(raw_mapping)?;
    let transport_artifact =
        logical_digest(&transport.canonical_bytes(manifest.sha256(), &mapping)?)?;
    ensure!(
        transport.archives.len() == version.modules.len()
            && transport
                .archives
                .iter()
                .all(|a| a.bytes <= MAX_ARCHIVE_BYTES),
        "package transport archive count or bound differs"
    );
    let (build_idx, build) = step(&att.steps, "build:registry-project")?;
    let (capture_idx, capture) = step(&att.steps, "capture:registry-package")?;
    let (seal_idx, seal) = step(&att.steps, "seal")?;
    let image = att
        .environment
        .images
        .get("verify")
        .context("sealed verifier image missing")?;
    ensure!(
        image
            .rsplit_once("@sha256:")
            .is_some_and(|(_, d)| is_sha256(d) && d == build_profile.verifier_image_sha256())
            && build.image == *image
            && capture.image == *image
            && build.sandbox == "job:gvisor-qed"
            && capture.sandbox == "trusted"
            && build_idx < capture_idx
            && capture_idx < seal_idx
            && build.kind == StepKind::Build
            && build.counts
            && build.verdict == StepVerdict::Ok
            && build.exit_code == Some(0)
            && build.signal.is_none()
            && capture.kind == StepKind::Analyze
            && !capture.counts
            && capture.verdict == StepVerdict::Ok
            && capture.exit_code == Some(0)
            && capture.signal.is_none()
            && seal.kind == StepKind::Seal
            && seal.counts
            && seal.verdict == StepVerdict::Ok,
        "sealed registry capture or build step differs"
    );
    sealed_strict_execution(build, image)?;
    let closure = output(build, "registry_closure_sha256")?;
    ensure!(
        output(build, "registry_build_key")? == version.build_key
            && output(build, "registry_source_tree_sha256")? == tree.sha256()
            && output(build, "registry_source_lock_sha256")? == lock.sha256,
        "sealed package build identity differs"
    );
    ensure!(
        !coverage.is_empty() && coverage.len() <= MAX_COVERAGE_BYTES,
        "coverage evidence exceeds bound"
    );
    let coverage_artifact = logical_digest(coverage)?;
    ensure!(
        output(capture, "package_manifest_sha256")? == manifest.sha256()
            && output(capture, "lake_transport_sha256")? == transport_artifact.sha256()
            && output(capture, "coverage_sha256")? == coverage_artifact.sha256()
            && capture
                .outputs
                .get("coverage_bytes")
                .and_then(Value::as_u64)
                == Some(coverage_artifact.bytes()),
        "sealed package capture identity differs"
    );
    let value: Value = serde_json::from_slice(coverage)?;
    ensure!(
        canonical::to_vec(&value)? == coverage,
        "coverage evidence is not exact canonical JSON"
    );
    let header: CoverageIdentity = serde_json::from_value(value)?;
    let preceding = att.steps[..capture_idx]
        .iter()
        .map(canonical::sha256_of_serializable)
        .collect::<Result<Vec<_>, _>>()?;
    ensure!(
        header.schema
            == (if dependent.is_some() {
                DEPENDENT_COVERAGE_SCHEMA
            } else {
                "qed.registry-package-coverage/v2"
            })
            && header.package_manifest_sha256 == manifest.sha256()
            && header.lake_transport_sha256 == transport_artifact.sha256()
            && header.build_key == version.build_key
            && header.source_lock_sha256 == lock.sha256
            && header.toolchain_manifest_sha256 == version.build.toolchain_manifest_sha256
            && header.build_profile_sha256 == version.build.build_profile_sha256
            && header.run_id == att.run.run_id
            && header.image == *image
            && header.preceding_step_sha256 == preceding,
        "coverage report differs from sealed producer run"
    );
    header.archive_readback.validate(version, transport)?;
    let (archive_idx, archive_step) = step(&att.steps, "measure:registry-lake-archive-readback")?;
    let (hash_idx, hash_step) = step(&att.steps, "measure:registry-lake-file-hashes")?;
    for s in [hash_step, archive_step] {
        sealed_strict_execution(s, image)?;
        ensure!(
            s.kind == StepKind::Analyze && !s.counts,
            "sealed transport observation differs"
        );
    }
    ensure!(
        hash_idx < archive_idx
            && archive_idx < capture_idx
            && output(archive_step, "archive_readback_sha256")?
                == header.archive_readback.digest()?,
        "sealed archive restoration differs from transport coverage"
    );
    output(archive_step, "binary_sha256")?;
    let (check_idx, check) = step(&att.steps, "check:modules")?;
    let (export_idx, export) = step(&att.steps, "export:project")?;
    let (analyze_idx, analyze) = step(&att.steps, "analyze")?;
    sealed_strict_execution(check, image)?;
    sealed_strict_execution(export, image)?;
    ensure!(
        check_idx < export_idx
            && export_idx < analyze_idx
            && export.kind == StepKind::Export
            && export.counts,
        "sealed project export differs"
    );
    let names: Vec<_> = version
        .modules
        .iter()
        .map(|m| m.identity.module.as_str())
        .collect();
    let dependencies = match (dependent, header.dependent.as_ref()) {
        (Some(input), Some(coverage)) => validate_dependent_lineage(
            input,
            coverage,
            version,
            toolchain_manifest,
            build_profile,
            build,
            &header.root_olean_sha256,
            &lock.sha256,
            lock.size,
        )?,
        (None, None) => {
            ensure!(
                build.outputs.get("registry_override_sha256") == Some(&Value::Null)
                    && build
                        .outputs
                        .get("registry_dependencies")
                        .is_none_or(|value| value.as_array().is_some_and(Vec::is_empty)),
                "leaf capture has dependent build evidence"
            );
            Vec::new()
        }
        _ => anyhow::bail!("dependent capture schema or independent selection differs"),
    };
    let replay_names = header.dependent.as_ref().map_or_else(
        || names.clone(),
        |d| d.replay_modules.iter().map(String::as_str).collect(),
    );
    ensure!(
        build_idx < check_idx
            && check_idx < analyze_idx
            && analyze_idx < capture_idx
            && check.kind == StepKind::Analyze
            && check.image == *image
            && check.sandbox == "job:gvisor-qed"
            && check.exit_code == Some(0)
            && check.signal.is_none()
            && check.counts
            && check.verdict == StepVerdict::Ok
            && check.outputs.get("root_imports") == Some(&serde_json::json!(replay_names))
            && output(check, "root_olean_sha256")? == header.root_olean_sha256
            && check
                .outputs
                .get("root_olean_bytes")
                .and_then(Value::as_u64)
                == Some(header.root_olean_bytes)
            && (1..=MAX_VIEW_BYTES as u64).contains(&header.root_olean_bytes),
        "sealed synthetic root differs from coverage report"
    );
    ensure!(
        analyze.kind == StepKind::Analyze
            && analyze.image == *image
            && analyze.sandbox == "trusted"
            && analyze.exit_code == Some(0)
            && analyze.signal.is_none()
            && analyze.counts
            && analyze.verdict == StepVerdict::Ok
            && output(analyze, "project_export_sha256")? == header.axioms.export_sha256
            && header
                .axioms
                .modules
                .iter()
                .map(|m| m.module.as_str())
                .eq(replay_names.iter().copied()),
        "coverage axiom evidence differs from checked project export or module roster"
    );
    if dependent.is_some() {
        ensure!(
            check.command.len() == 3 + replay_names.len()
                && check.command[0] == REGISTRY_DEPENDENT_MODCHECK
                && check.command[1] == "--root"
                && check.command[2] == "/work/root/QedRoot.olean"
                && check.command[3..]
                    .iter()
                    .map(String::as_str)
                    .eq(replay_names.iter().copied()),
            "dependent synthetic root command differs from complete replay roster"
        );
    }
    if dependent.is_some() {
        header.axioms.validate_dependent()?;
    }
    // The first registry profile requires both counted fresh kernels and every
    // configured advisory export reader. A sealed Pass alone is not this roster.
    let kernels = [
        ("lean-4.33.1", true),
        ("lean4lean-4.33.1", true),
        ("lean-default-4.36", false),
        ("lean-paranoid-4.36", false),
        ("nanoda-4.36", false),
        ("con-leche-4.36", false),
        ("con-ron-4.36", false),
    ];
    let mut last_kernel = analyze_idx;
    let mut verdicts = BTreeMap::new();
    for (name, fresh) in kernels {
        let name = format!("kernel:{name}");
        let (idx, kernel) = step(&att.steps, &name)?;
        sealed_strict_execution(kernel, image)?;
        ensure!(
            analyze_idx < idx
                && idx < hash_idx
                && kernel.kind == StepKind::Kernel
                && kernel.counts == fresh
                && kernel.outputs.get("input").and_then(Value::as_str)
                    == Some(if fresh { "fresh" } else { "export" }),
            "sealed kernel roster differs from the qualified ordinary profile"
        );
        output(kernel, "binary_sha256")?;
        if fresh {
            ensure!(
                kernel
                    .command
                    .ends_with(&["--fresh".into(), "QedRoot".into()]),
                "sealed fresh kernel target differs"
            );
        } else {
            ensure!(
                output(kernel, "export_sha256")? == header.axioms.export_sha256
                    && ![
                        "checked_export_sha256",
                        "left_out_unsafe",
                        "left_out_partial",
                        "left_out"
                    ]
                    .iter()
                    .any(|key| kernel.outputs.contains_key(*key)),
                "sealed export kernel did not check the exact complete export"
            );
        }
        verdicts.insert(name, StepVerdict::Ok);
        last_kernel = last_kernel.max(idx);
    }
    ensure!(
        att.claim.kernels == verdicts
            && att
                .steps
                .iter()
                .filter(|s| s.kind == StepKind::Kernel)
                .count()
                == verdicts.len(),
        "sealed kernel summary differs from admitted roster"
    );
    ensure!(
        header.views.len() == 2 * (names.len() + 1),
        "sealed coverage view roster differs"
    );
    let mut coverage_views = Vec::new();
    let mut coverage_total = 0u64;
    for (observer, label) in [("lean", "lean"), ("lean4_lean", "lean4lean")] {
        let (observe_index, observe) =
            step(&att.steps, &format!("observe:registry-package:{label}"))?;
        ensure!(
            last_kernel < observe_index
                && observe_index < hash_idx
                && observe.kind == StepKind::Analyze
                && !observe.counts
                && observe.verdict == StepVerdict::Ok
                && observe.exit_code == Some(0)
                && observe.signal.is_none()
                && observe.sandbox == "job:gvisor-qed"
                && observe.image == *image
                && observe.outputs.get("modules") == Some(&serde_json::json!(names)),
            "sealed registry observer step differs"
        );
        sealed_strict_execution(observe, image)?;
        output(observe, "binary_sha256")?;
        for (index, target) in names.iter().copied().chain(["QedRoot"]).enumerate() {
            let mut rows = header
                .views
                .iter()
                .filter(|v| v.observer == observer && v.target == target);
            let view = rows.next().context("sealed coverage view missing")?;
            ensure!(
                rows.next().is_none()
                    && view.mode
                        == if target == "QedRoot" {
                            "fresh"
                        } else {
                            "module"
                        }
                    && view.step == observe.idx
                    && view.file.path == format!("registry-capture/evidence/{label}-{index}.json")
                    && (1..=MAX_VIEW_BYTES as u64).contains(&view.file.bytes)
                    && is_sha256(&view.file.sha256),
                "sealed coverage file identity differs"
            );
            coverage_total = coverage_total
                .checked_add(view.file.bytes)
                .context("coverage view size overflow")?;
            ensure!(
                coverage_total <= MAX_VIEWS_BYTES as u64,
                "coverage view aggregate exceeds bounds"
            );
            coverage_views.push(CoverageLink {
                observer: observer.into(),
                target: target.into(),
                sha256: view.file.sha256.clone(),
                bytes: view.file.bytes as i64,
            });
        }
    }
    coverage_views.sort_by(|a, b| (&a.observer, &a.target).cmp(&(&b.observer, &b.target)));
    let mut selection = BTreeMap::new();
    for artifact in [
        &manifest,
        &tree,
        &toolchain,
        &build_profile_artifact,
        &transport_artifact,
        &coverage_artifact,
    ] {
        add_selection(&mut selection, artifact.sha256(), artifact.bytes())?;
    }
    add_selection(&mut selection, mapping.sha256(), mapping.bytes())?;
    add_selection(
        &mut selection,
        &header.root_olean_sha256,
        header.root_olean_bytes,
    )?;
    for view in &coverage_views {
        add_selection(&mut selection, &view.sha256, view.bytes as u64)?;
    }
    let mut files_out = Vec::new();
    for f in &version.files {
        add_selection(&mut selection, &f.sha256, f.size)?;
        files_out.push(Link {
            name: f.path.clone(),
            sha256: f.sha256.clone(),
            bytes: f.size as i64,
        });
    }
    ensure!(
        module_views.len() == version.modules.len(),
        "package module view roster differs"
    );
    let mut total_views = 0usize;
    let mut views = Vec::new();
    for module in &version.modules {
        let source_path = format!("{}.lean", module.identity.module.replace('.', "/"));
        ensure!(
            files.get(source_path.as_str()).is_some_and(
                |f| f.role == ArtifactRole::Source && f.sha256 == module.identity.source_sha256
            ),
            "module source differs from frozen package file"
        );
        let raw = module_views
            .get(&module.identity.module)
            .context("package module view missing")?;
        total_views = total_views.saturating_add(raw.len());
        ensure!(
            !raw.is_empty()
                && raw.len() <= MAX_VIEW_BYTES
                && total_views <= MAX_VIEWS_BYTES
                && sha256_hex(raw) == module.identity.closure_sha256,
            "module view digest or bound differs"
        );
        if let (Some(input), Some(coverage)) = (dependent, header.dependent.as_ref()) {
            validate_dependent_view(
                raw,
                module,
                version,
                coverage,
                input.children,
                toolchain_manifest,
            )?;
        }
        add_selection(
            &mut selection,
            &module.identity.closure_sha256,
            raw.len() as u64,
        )?;
        views.push(Link {
            name: module.identity.module.clone(),
            sha256: module.identity.closure_sha256.clone(),
            bytes: raw.len() as i64,
        });
    }
    ensure!(
        coverage_total
            .saturating_add(total_views as u64)
            .saturating_add(coverage.len() as u64)
            <= MAX_VIEWS_BYTES as u64,
        "combined captured package evidence exceeds bound"
    );
    let mut archives = Vec::new();
    for a in &transport.archives {
        add_selection(&mut selection, &a.sha256, a.bytes)?;
        archives.push(ArchiveLink {
            input_hash: a.input_hash.clone(),
            lake_hash: a.lake_hash.clone(),
            sha256: a.sha256.clone(),
            bytes: a.bytes as i64,
        });
    }
    let run_id = Uuid::parse_str(&att.run.run_id)?;
    let record = CaptureRecord {
        verification_id,
        run_id,
        attestation_sha256: att.attestation_sha256.clone(),
        manifest_sha256: manifest.sha256().into(),
        transport_sha256: transport_artifact.sha256().into(),
        coverage_sha256: coverage_artifact.sha256().into(),
        coverage_bytes: coverage_artifact.bytes() as i64,
        root_olean_sha256: header.root_olean_sha256,
        root_olean_bytes: header.root_olean_bytes as i64,
        closure_sha256: closure.into(),
        repository: version.build.repository.clone(),
        subdirectory: version.build.subdirectory.clone(),
        spdx_id: entitlement.license.spdx_id().into(),
        source_policy_sha256: entitlement.policy_sha256.into(),
        source_review_sha256: entitlement.review_evidence_sha256.into(),
    };
    Ok(ValidatedCapture {
        version: VersionRow {
            manifest_bytes: manifest.bytes() as i64,
            build_key: version.build_key.clone(),
            source_tree_sha256: tree.sha256().into(),
            source_tree_bytes: tree.bytes() as i64,
            toolchain_manifest_sha256: toolchain.sha256().into(),
            toolchain_manifest_bytes: toolchain.bytes() as i64,
            build_profile_sha256: build_profile_artifact.sha256().into(),
            build_profile_bytes: build_profile_artifact.bytes() as i64,
            project_key,
            commit: subject.commit.clone(),
            toolchain: subject.toolchain_file.clone(),
            source_lock_sha256: lock.sha256.clone(),
            file_count: files_out.len() as i32,
            view_count: views.len() as i32,
        },
        transport: TransportRow {
            transport_bytes: transport_artifact.bytes() as i64,
            mapping_sha256: mapping.sha256().into(),
            mapping_bytes: mapping.bytes() as i64,
            archive_count: archives.len() as i32,
        },
        record,
        files: files_out,
        views,
        archives,
        coverage_views,
        selection,
        dependencies,
    })
}

pub(super) fn validate(input: AdmissionInput<'_>) -> anyhow::Result<Validated> {
    let AdmissionInput {
        evidence,
        version,
        source_tree,
        toolchain_manifest,
        build_profile,
        transport,
        raw_mapping,
        coverage,
        module_views,
        dependent,
        entitlement,
    } = input;
    let captured = validate_capture(PendingCaptureInput {
        verification_id: evidence.verification_id(),
        attestation: evidence.attestation(),
        version,
        source_tree,
        toolchain_manifest,
        build_profile,
        transport,
        raw_mapping,
        coverage,
        module_views,
        dependent,
        entitlement,
    })?;
    let inclusion = evidence.inclusion();
    let target = inclusion.target();
    let head = inclusion.head();
    let c = captured.record;
    ensure!(
        target.attestation_sha256 == c.attestation_sha256
            && target.seq > 0
            && target.seq <= head.seq
            && head.seq <= i64::MAX as u64
            && captured
                .dependencies
                .iter()
                .all(|d| d.signed_head_seq < target.seq
                    && d.signing_key_sha256 == inclusion.trusted_key_sha256()),
        "signed inclusion differs from selected package proof"
    );
    let record = PublicPackageAdmission {
        build_key: captured.version.build_key.clone(),
        build_profile_sha256: captured.version.build_profile_sha256.clone(),
        manifest_sha256: c.manifest_sha256.clone(),
        transport_sha256: c.transport_sha256.clone(),
        verification_id: c.verification_id,
        run_id: c.run_id,
        finished_at: evidence.attestation().run.finished_at.clone(),
        attestation_sha256: c.attestation_sha256.clone(),
        coverage_sha256: c.coverage_sha256.clone(),
        log_entry_seq: target.seq,
        log_entry_sha256: target.entry_sha256.clone(),
        signed_head_seq: head.seq,
        signed_head_sha256: head.head.clone(),
        signing_key_sha256: inclusion.trusted_key_sha256().into(),
    };
    let admission = AdmissionRow {
        manifest_sha256: c.manifest_sha256,
        transport_sha256: c.transport_sha256,
        run_id: c.run_id,
        attestation_sha256: c.attestation_sha256,
        log_entry_seq: record.log_entry_seq as i64,
        log_entry_sha256: record.log_entry_sha256.clone(),
        signed_head_seq: record.signed_head_seq as i64,
        signed_head_sha256: record.signed_head_sha256.clone(),
        signing_key_sha256: record.signing_key_sha256.clone(),
        head_key_id: head.key_id.clone(),
        head_signature: head.signature.clone(),
        coverage_sha256: c.coverage_sha256,
        coverage_bytes: c.coverage_bytes,
        root_olean_sha256: c.root_olean_sha256,
        root_olean_bytes: c.root_olean_bytes,
        closure_sha256: c.closure_sha256,
        spdx_id: c.spdx_id,
        source_policy_sha256: c.source_policy_sha256,
        source_review_sha256: c.source_review_sha256,
        dependency_count: captured.dependencies.len() as i32,
    };
    Ok(Validated {
        record,
        version: captured.version,
        transport: captured.transport,
        admission,
        files: captured.files,
        views: captured.views,
        archives: captured.archives,
        coverage_views: captured.coverage_views,
        selection: captured.selection,
        dependencies: captured.dependencies,
    })
}
