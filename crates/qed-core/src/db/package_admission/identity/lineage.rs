//! Reconstruct the dependent capture's exact closure from independently signed
//! child proofs. Current policy and immutable link eligibility are checked again
//! in the same transaction that records the pending or admitted index.

use super::{output, step};
use crate::{
    attestation::Subject,
    canonical,
    db::package_admission::{DependentAdmissionInput, RegistryAdmissionDependency},
    package::{
        ClosureRequest, DEPENDENT_VIEW_SCHEMA, ImportOrigin, LakeSourcePins,
        MAX_REGISTRY_CAPTURE_DEPENDENCIES, ModuleRecord, PackageVersion, REGISTRY_LAYOUT_V1,
        RegistryBuildProfile, RegistryCoverageRoot, RegistryDependencyEvidence,
        RegistryDependentCoverage, Scope, SelectedDependencyLineage, SelectedPackage,
        ToolchainManifest, ToolchainSelection, project_lake_overrides, resolve_closure,
        validate_registry_lineage,
    },
    project::RepoId,
    run::{StepKind, StepRecord, StepVerdict},
};
use anyhow::{Context as _, ensure};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

struct CheckedChild {
    pins: LakeSourcePins,
    children: Vec<RegistryDependencyEvidence>,
}

fn checked_child(child: &RegistryAdmissionDependency) -> anyhow::Result<CheckedChild> {
    let e = &child.evidence;
    let proof = &child.proof;
    let target = proof.inclusion().target();
    let head = proof.inclusion().head();
    let att = proof.attestation();
    let version = &child.version;
    ensure!(
        proof.verification_id() == e.verification_id
            && target.attestation_sha256 == e.attestation_sha256
            && target.seq == e.log_entry_seq
            && target.entry_sha256 == e.log_entry_sha256
            && head.seq == e.signed_head_seq
            && head.head == e.signed_head_sha256
            && proof.inclusion().trusted_key_sha256() == e.signing_key_sha256
            && version.digest()? == e.manifest_sha256
            && version.build_key == e.build_key,
        "independently signed dependency differs from exact selected admission"
    );
    let Subject::Project(subject) = &att.subject else {
        anyhow::bail!("dependency proof is not a public repository project")
    };
    ensure!(
        RepoId::parse(&subject.repo)?.key() == version.build.repository
            && subject.commit == version.build.commit
            && subject.path.as_deref().unwrap_or_default() == version.build.subdirectory,
        "dependency proof source differs"
    );
    let (build_index, build) = step(&att.steps, "build:registry-project")?;
    let (capture_index, capture) = step(&att.steps, "capture:registry-package")?;
    ensure!(
        build_index < capture_index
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
            && output(build, "registry_build_key")? == version.build_key
            && output(build, "registry_source_tree_sha256")? == version.build.source_tree_sha256
            && output(capture, "package_manifest_sha256")? == e.manifest_sha256
            && output(capture, "lake_transport_sha256")? == e.transport_sha256,
        "dependency signed capture differs"
    );
    output(capture, "coverage_sha256")?;
    let pins = LakeSourcePins::parse(&child.raw_lock)?;
    ensure!(
        output(build, "registry_source_lock_sha256")? == pins.sha256()
            && subject.manifest_sha256 == pins.sha256(),
        "dependency signed source lock differs"
    );
    let children = match build.outputs.get("registry_dependencies") {
        None if version.build.dependency_edges.is_empty() => Vec::new(),
        Some(serde_json::Value::Array(v)) if v.len() <= MAX_REGISTRY_CAPTURE_DEPENDENCIES => {
            serde_json::from_value(serde_json::Value::Array(v.clone()))?
        }
        _ => anyhow::bail!("dependency signed lineage is absent or unsupported"),
    };
    ensure!(
        children.is_empty() == version.build.dependency_edges.is_empty(),
        "dependency committed lineage differs from build graph"
    );
    Ok(CheckedChild { pins, children })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn validate_dependent_lineage(
    input: DependentAdmissionInput<'_>,
    coverage: &RegistryDependentCoverage,
    version: &PackageVersion,
    tc: &ToolchainManifest,
    build_profile: &RegistryBuildProfile,
    build: &StepRecord,
    root_sha: &str,
    lock_sha: &str,
    lock_bytes: u64,
) -> anyhow::Result<Vec<RegistryDependencyEvidence>> {
    ensure!(
        (1..=MAX_REGISTRY_CAPTURE_DEPENDENCIES).contains(&input.children.len())
            && coverage.dependencies.len() == input.children.len(),
        "dependent capture selection count differs"
    );
    let pins = LakeSourcePins::parse(input.raw_lock)?;
    ensure!(
        pins.sha256() == lock_sha
            && pins.bytes() == lock_bytes
            && pins.package() == version.build.package,
        "dependent capture source lock differs"
    );
    let selected = input
        .children
        .iter()
        .map(|c| c.evidence.clone())
        .collect::<Vec<_>>();
    ensure!(
        coverage.dependencies == selected
            && build.outputs.get("registry_dependencies")
                == Some(&serde_json::to_value(&selected)?),
        "dependent capture lineage differs from sealed build"
    );
    ensure!(
        version
            .build
            .dependency_edges
            .iter()
            .map(|e| e.name.as_str())
            .eq(pins.direct_pins().map(|p| p.name.as_str())),
        "dependent direct edge order differs from original lock"
    );
    let checked = input
        .children
        .iter()
        .map(checked_child)
        .collect::<anyhow::Result<Vec<_>>>()?;
    let lineage = input
        .children
        .iter()
        .zip(&checked)
        .map(|(c, checked)| SelectedDependencyLineage {
            manifest: &c.version,
            evidence: &c.evidence,
            source_pins: &checked.pins,
            dependencies: &checked.children,
        })
        .collect::<Vec<_>>();
    validate_registry_lineage(&pins, &lineage)?;
    let request = ClosureRequest {
        scope: Scope::Public,
        toolchain_manifest_sha256: version.build.toolchain_manifest_sha256.clone(),
        build_profile_sha256: version.build.build_profile_sha256.clone(),
        platform: version.build.platform.clone(),
        layout_version: REGISTRY_LAYOUT_V1.into(),
        dependencies: version.build.dependency_edges.clone(),
    };
    let tc_roots = tc
        .roots()
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    // The child proof is independently signed. This structural reconstruction does
    // not grant redistribution; the immutable current-policy DB guard follows it.
    let descriptors = input
        .children
        .iter()
        .map(|c| {
            Ok(SelectedPackage {
                manifest_sha256: &c.evidence.manifest_sha256,
                scoped_build: c.version.build.scoped(Scope::Public)?,
                manifest: &c.version,
                authorized_for: Scope::Public,
                admitted_and_redistributable: true,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let plan = resolve_closure(
        &request,
        &ToolchainSelection {
            manifest_sha256: &request.toolchain_manifest_sha256,
            platform: tc.platform(),
            roots: &tc_roots,
            modules: tc.modules(),
            authorized_for: Scope::Public,
            qualified: true,
        },
        &descriptors,
    )?;
    let manifests = input
        .children
        .iter()
        .map(|c| &c.version)
        .collect::<Vec<_>>();
    let override_projection =
        project_lake_overrides(&pins, &plan, &manifests, build_profile.override_version())?;
    ensure!(
        coverage.closure_sha256 == plan.digest()?
            && coverage.closure_sha256 == output(build, "registry_closure_sha256")?
            && coverage.override_sha256 == override_projection.stock_json_sha256()
            && coverage.override_sha256 == output(build, "registry_override_sha256")?,
        "dependent closure or actual Lake override differs from exact source and selected manifests"
    );
    let own = version
        .modules
        .iter()
        .map(|m| m.identity.module.clone())
        .collect::<Vec<_>>();
    let mut full = own.clone();
    for c in input.children {
        ensure!(
            c.version.modules.len() <= 16,
            "child module roster exceeds qualified limit"
        );
        full.extend(c.version.modules.iter().map(|m| m.identity.module.clone()));
    }
    full.sort();
    ensure!(
        full.windows(2).all(|w| w[0] < w[1])
            && full.len() <= 16 * (1 + MAX_REGISTRY_CAPTURE_DEPENDENCIES)
            && coverage.own_modules == own
            && coverage.replay_modules == full,
        "dependent own or complete replay roster differs"
    );
    let mut roots = vec![
        RegistryCoverageRoot::Toolchain {
            manifest_sha256: version.build.toolchain_manifest_sha256.clone(),
        },
        RegistryCoverageRoot::Local {
            source_tree_sha256: version.build.source_tree_sha256.clone(),
        },
    ];
    roots.extend(selected.iter().map(|e| RegistryCoverageRoot::Dependency {
        manifest_sha256: e.manifest_sha256.clone(),
    }));
    roots.push(RegistryCoverageRoot::Synthetic {
        olean_sha256: root_sha.into(),
    });
    ensure!(
        coverage.roots == roots,
        "dependent capture root slots differ"
    );
    // Disallow a local namespace conflict with any selected or toolchain root.
    let mut seen = tc_roots.into_iter().collect::<BTreeSet<_>>();
    for c in input.children {
        for r in &c.version.mount_layout.module_roots {
            ensure!(seen.insert(r.clone()), "overlapping dependency root");
        }
    }
    for r in &version.mount_layout.module_roots {
        ensure!(seen.insert(r.clone()), "overlapping own module root");
    }
    Ok(selected)
}

#[derive(Deserialize)]
struct ViewHeader {
    schema: String,
    observer_schema: String,
    lean_githash: String,
    target: String,
    mode: String,
    global_level: String,
    import_state: String,
    finalizer: String,
    load_ir_sig: bool,
    finalized_is_module: bool,
    trust_level: u32,
    ordinary_names_disjoint: bool,
    ordinary_selected_constants_match: bool,
    toolchain_manifest_sha256: String,
    roots: Vec<ImportOrigin>,
    toolchain_root_index: usize,
    effective_search_order: Vec<usize>,
    direct_imports: Vec<ViewImport>,
    modules: Vec<ViewModule>,
    parts: Vec<ViewPart>,
    target_loaded_oleans: Vec<ViewRegion>,
}
#[derive(Deserialize)]
struct ViewImport {
    module: String,
    import_all: bool,
    is_exported: bool,
    is_meta: bool,
}
#[derive(Deserialize)]
struct ViewModule {
    module: String,
    oleans: Vec<ViewRegion>,
    ir_parts: Vec<ViewRegion>,
}
#[derive(Deserialize, PartialEq, Eq)]
struct ViewRegion {
    root_index: usize,
    path: String,
    part: String,
    bytes: u64,
}
#[derive(Deserialize)]
struct ViewPart {
    region: ViewRegion,
    sha256: String,
}

/// Exact normalized own-module evidence must name the actual lock-ordered roots and
/// every ordered direct import, including its flags and exact compiled part identities.
pub(super) fn validate_dependent_view(
    raw: &[u8],
    module: &ModuleRecord,
    version: &PackageVersion,
    coverage: &RegistryDependentCoverage,
    children: &[RegistryAdmissionDependency],
    tc: &ToolchainManifest,
) -> anyhow::Result<()> {
    let value: serde_json::Value = serde_json::from_slice(raw)?;
    ensure!(
        canonical::to_vec(&value)? == raw,
        "dependent normalized view is not canonical"
    );
    let v: ViewHeader = serde_json::from_value(value)?;
    let roots = std::iter::once(ImportOrigin::Toolchain)
        .chain(std::iter::once(ImportOrigin::Local))
        .chain(coverage.dependencies.iter().map(|e| ImportOrigin::Package {
            manifest_sha256: e.manifest_sha256.clone(),
        }))
        .collect::<Vec<_>>();
    ensure!(
        v.schema == DEPENDENT_VIEW_SCHEMA
            && v.observer_schema == "qed.module-import-observation/v2"
            && v.lean_githash == "819816b2e0a3bf405af45ae5c7af2491d8f5bee6"
            && v.global_level == "private"
            && v.import_state == "isolated-core"
            && v.finalizer == "Lean.Environment.finalizeImport"
            && !v.load_ir_sig
            && v.finalized_is_module
            && v.trust_level == 0
            && v.ordinary_names_disjoint
            && v.ordinary_selected_constants_match,
        "dependent normalized observer profile differs"
    );
    ensure!(
        v.target == module.identity.module
            && v.mode == "module"
            && v.toolchain_manifest_sha256 == module.identity.toolchain_manifest_sha256
            && v.roots == roots
            && v.toolchain_root_index == 0
            && v.effective_search_order
                .iter()
                .copied()
                .eq((0..roots.len()).chain([0]))
            && v.direct_imports.len() == module.imports.len()
            && v.modules.len() <= 2048
            && v.parts.len() <= 10240
            && v.target_loaded_oleans.len() == 1,
        "dependent normalized root or import roster differs"
    );
    let parts = v
        .parts
        .iter()
        .map(|p| ((p.region.root_index, p.region.path.as_str()), p))
        .collect::<BTreeMap<_, _>>();
    let names = v
        .modules
        .iter()
        .map(|m| (m.module.as_str(), m))
        .collect::<BTreeMap<_, _>>();
    ensure!(
        parts.len() == v.parts.len() && names.len() == v.modules.len(),
        "dependent normalized view has repeated region or module"
    );
    let part = |r: &ViewRegion| -> anyhow::Result<&str> {
        let p = parts
            .get(&(r.root_index, r.path.as_str()))
            .context("dependent normalized part missing")?;
        ensure!(
            p.region == *r && r.root_index < roots.len() && r.bytes > 0,
            "dependent normalized region differs"
        );
        Ok(&p.sha256)
    };
    let own_file = version
        .files
        .iter()
        .find(|f| f.path == module.parts[0].path)
        .context("dependent own artifact missing")?;
    let own = &v.target_loaded_oleans[0];
    ensure!(
        own.root_index == 1
            && own.bytes == own_file.size
            && own.part == "olean"
            && own.path == format!("{}.olean", module.identity.module.replace('.', "/"))
            && part(own)? == module.parts[0].sha256,
        "dependent normalized own part differs"
    );
    for (observed, record) in v.direct_imports.iter().zip(&module.imports) {
        let imported = names
            .get(observed.module.as_str())
            .context("dependent normalized direct import missing")?;
        let first = imported
            .oleans
            .first()
            .context("dependent normalized import has no ordinary part")?;
        ensure!(
            observed.module == record.module
                && record.mode
                    == format!(
                        "lean4331-a{}-e{}-m{}",
                        u8::from(observed.import_all),
                        u8::from(observed.is_exported),
                        u8::from(observed.is_meta)
                    )
                && roots.get(first.root_index) == Some(&record.origin),
            "dependent ordered import origin or flags differ"
        );
        let regions = imported
            .oleans
            .iter()
            .chain(&imported.ir_parts)
            .collect::<Vec<_>>();
        ensure!(
            regions.len() == record.parts.len(),
            "dependent import part count differs"
        );
        for (region, expected) in regions.iter().zip(&record.parts) {
            let suffix = match expected.kind {
                crate::package::PartKind::Olean => "olean",
                crate::package::PartKind::OleanServer => "olean.server",
                crate::package::PartKind::OleanPrivate => "olean.private",
                crate::package::PartKind::IrSig => "ir.sig",
                crate::package::PartKind::Ir => "ir",
            };
            ensure!(
                region.root_index == first.root_index
                    && region.part == suffix
                    && region.path == format!("{}.{}", record.module.replace('.', "/"), suffix)
                    && part(region)? == expected.sha256,
                "dependent normalized import part differs"
            );
        }
        match &record.origin {
            ImportOrigin::Toolchain => {
                let listed = tc
                    .modules()
                    .iter()
                    .find(|m| m.module == record.module)
                    .context("toolchain import missing")?;
                ensure!(
                    listed.parts == record.parts,
                    "exact toolchain import differs"
                );
            }
            ImportOrigin::Local => {}
            ImportOrigin::Package { manifest_sha256 } => {
                let dep = children
                    .iter()
                    .find(|c| c.evidence.manifest_sha256 == *manifest_sha256)
                    .context("imported package not selected")?;
                let listed = dep
                    .version
                    .modules
                    .iter()
                    .find(|m| m.identity.module == record.module)
                    .context("imported dependency module missing")?;
                ensure!(
                    listed.parts.len() == record.parts.len()
                        && listed
                            .parts
                            .iter()
                            .zip(&record.parts)
                            .all(|(a, b)| a.kind == b.kind && a.sha256 == b.sha256),
                    "exact dependency import parts differ"
                );
                for r in regions {
                    let path = format!(".lake/build/lib/lean/{}", r.path);
                    let f = dep
                        .version
                        .files
                        .iter()
                        .find(|f| f.path == path)
                        .context("imported dependency file missing")?;
                    ensure!(
                        f.size == r.bytes && f.sha256 == part(r)?,
                        "exact dependency import length differs"
                    );
                }
            }
        }
    }
    Ok(())
}
