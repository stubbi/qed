//! Capture reusable ordinary package identities after the complete project check.
//!
//! A capture failure never manufactures a proof verdict or package admission. The
//! exact producer, module and fresh-import views, axiom evidence and independent
//! check invocations are bound before the ordinary attestation is sealed.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, ensure};
use qed_core::{
    canonical,
    package::{ArchiveReadback, Layout, REGISTRY_LAYOUT_V1, SourceTreeEntry},
    run::{RunResult, StepKind, StepRecord, StepVerdict},
};
use serde::Serialize;
use serde_json::json;

use super::{
    Context, Recorder, classify_export,
    dependency_capture::{self, digest_output, isolated_ok, step, validate_core_env},
};
use crate::{
    dependency_coverage::{
        BaseAxiomEvidence, ObservedModuleDeclarations, checked_package_declarations,
    },
    env::{KernelInput, ROOT_MODULE},
    import_observation::{self, BoundObservation, Mode, Observer, Root, RootRole},
    lake_archive_readback::{RestorePlan, measure_restored},
    lake_capture,
    package_producer::{self, AssembledPackage, StockHashPlan},
    package_view::{
        OrdinaryModuleProjection, OrdinaryPackageViewBindings, project_ordinary_module,
    },
    registry_build::{RegistryBuildPlan, RegistryBuildSpec},
};

const MAX_MODULES: usize = 16;
const MAX_EVIDENCE: usize = 512 << 20;
const MAX_VIEW_BYTES: usize = 32 << 20;
const MAX_REPORT_BYTES: usize = 8 << 20;
const MAX_RAW_VIEW_BYTES: u64 = 16 << 20;
const MAX_CAPTURE_EXPORT_BYTES: u64 = 256 << 20;
pub const CAPTURE_STEP: &str = "capture:registry-package";

/// Exact frozen evidence file, always created by the trusted verifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegistryEvidenceFile {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Serialize)]
struct ViewEvidence {
    target: String,
    mode: Mode,
    observer: Observer,
    step: u32,
    file: RegistryEvidenceFile,
}

#[derive(Debug, Serialize)]
struct CoverageReport {
    schema: &'static str,
    package_manifest_sha256: String,
    lake_transport_sha256: String,
    build_key: String,
    source_lock_sha256: String,
    toolchain_manifest_sha256: String,
    build_profile_sha256: String,
    root_olean_sha256: String,
    root_olean_bytes: u64,
    run_id: String,
    image: String,
    views: Vec<ViewEvidence>,
    axioms: BaseAxiomEvidence,
    archive_readback: ArchiveReadback,
    preceding_step_sha256: Vec<String>,
}

/// Separate from the ordinary proof verdict. This is a candidate for exact
/// artifact storage and admission only after the worker independently checks
/// signed inclusion, current scope, source entitlement and durable bytes.
#[derive(Debug)]
pub struct RegistryPackageCapture {
    pub assembled: AssembledPackage,
    pub source_tree: qed_core::package::SourceTree,
    pub toolchain_manifest: qed_core::package::ToolchainManifest,
    pub build_profile: qed_core::package::RegistryBuildProfile,
    pub synthetic_root: RegistryEvidenceFile,
    pub coverage: RegistryEvidenceFile,
    pub transport_sha256: String,
    pub view_files: Vec<RegistryEvidenceFile>,
}

fn observer_label(observer: Observer) -> &'static str {
    match observer {
        Observer::Lean => "lean",
        Observer::Lean4Lean => "lean4lean",
    }
}

fn completed(ctx: &Context<'_>, modules: &[String], steps: &[StepRecord]) -> anyhow::Result<()> {
    validate_core_env(ctx.env)?;
    ensure!(
        RunResult::of_steps(steps) == RunResult::Pass
            && !modules.is_empty()
            && modules.len() <= MAX_MODULES,
        "registry capture requires a passing bounded ordinary package"
    );
    let image = ctx.executor.image();
    for name in ["build:registry-project", "check:modules", "export:project"] {
        let s = step(steps, name)?;
        isolated_ok(s, &image)?;
        ensure!(s.counts, "required package verification step did not count");
    }
    let check = step(steps, "check:modules")?;
    let module_check = ctx
        .env
        .module_check
        .as_ref()
        .context("module check is unavailable")?;
    let expected: Vec<_> = [
        module_check.display().to_string(),
        "--root".into(),
        "/work/root/QedRoot.olean".into(),
    ]
    .into_iter()
    .chain(modules.iter().cloned())
    .collect();
    ensure!(
        check.command == expected && check.outputs.get("root_imports") == Some(&json!(modules)),
        "synthetic root did not check the complete package module roster"
    );
    digest_output(check, "root_olean_sha256")?;
    let analyze = step(steps, "analyze")?;
    ensure!(
        analyze.kind == StepKind::Analyze && analyze.counts && analyze.verdict == StepVerdict::Ok,
        "ordinary project export analysis did not succeed"
    );
    let export_digest = digest_output(analyze, "project_export_sha256")?;
    for k in &ctx.env.kernels {
        let s = step(steps, &format!("kernel:{}", k.name))?;
        isolated_ok(s, &image)?;
        let binary = k.argv.first().context("kernel binary missing")?;
        ensure!(
            s.kind == StepKind::Kernel
                && s.counts == k.counts
                && digest_output(s, "binary_sha256")? == super::tool_sha256(Path::new(binary)),
            "kernel identity differs from the qualified profile"
        );
        match k.input {
            KernelInput::Fresh => ensure!(
                k.counts
                    && k.argv == [binary.clone(), "--fresh".into(), "{root}".into()]
                    && s.command == [binary.clone(), "--fresh".into(), ROOT_MODULE.into()]
                    && s.outputs.get("input").and_then(serde_json::Value::as_str) == Some("fresh"),
                "fresh counted kernel did not replay the complete root"
            ),
            KernelInput::Export => {
                let expected: Vec<_> = k
                    .argv
                    .iter()
                    .map(|arg| {
                        arg.replace("{export}", "/work/exports/project.ndjson")
                            .replace("{config}", &format!("/work/scratch/{}.json", k.name))
                    })
                    .collect();
                ensure!(
                    !k.counts
                        && s.command == expected
                        && s.outputs.get("input").and_then(serde_json::Value::as_str)
                            == Some("export")
                        && digest_output(s, "export_sha256")? == export_digest
                        && ![
                            "checked_export_sha256",
                            "left_out_unsafe",
                            "left_out_partial",
                            "left_out"
                        ]
                        .iter()
                        .any(|key| s.outputs.contains_key(*key)),
                    "export reader did not replay the complete exact package export"
                );
            }
            KernelInput::Module => anyhow::bail!("unsupported package capture kernel input"),
        }
    }
    Ok(())
}

// Two isolated Jobs per bounded package, not two Jobs per module. The fixed shell
// script passes validated module names as separate arguments, writes only to a
// fresh output directory and reads only the selected immutable roots.
fn observer_batch(
    ctx: &Context<'_>,
    lib: &Path,
    root: &Path,
    modules: &[String],
    observer: Observer,
) -> anyhow::Result<(crate::local::Command, PathBuf, String)> {
    let (_, reader) = dependency_capture::reader_path(ctx.env, observer)?;
    let binary_sha256 = super::tool_sha256(&reader);
    ensure!(
        qed_core::module::is_sha256(&binary_sha256),
        "pinned package view reader missing"
    );
    let tc = ctx.env.toolchain_dir.join("lib/lean");
    for module in modules {
        crate::spec::module_path(module)?;
    }
    let out = ctx
        .work
        .join(format!("registry-capture/raw-{}", observer_label(observer)));
    fs::create_dir(&out)?;
    let mut argv = vec!["/bin/sh".into(), "-c".into(),
        "set -eu; reader=$1; tc=$2; lib=$3; root=$4; out=$5; shift 5; \
         export LEAN_PATH=\"$tc:$lib\"; i=0; for target in \"$@\"; do \
         \"$reader\" --module \"$target\" --root \"$tc\" --root \"$lib\" > \"$out/$i.json\"; i=$((i+1)); done; \
         export LEAN_PATH=\"$tc:$lib:$root\"; \"$reader\" --fresh QedRoot --root \"$tc\" --root \"$lib\" --root \"$root\" > \"$out/fresh.json\"".into(),
        "registry-observe".into(), reader.display().to_string(), tc.display().to_string(), lib.display().to_string(), root.display().to_string(), out.display().to_string()];
    argv.extend(modules.iter().cloned());
    let mut command = ctx.base_cmd(argv, Path::new("/tmp"));
    command.env = ctx.lean_env(&format!("{}:{}", tc.display(), lib.display()));
    command
        .ro
        .extend([tc, lib.to_path_buf(), root.to_path_buf()]);
    command.rw.push(out.clone());
    command.max_file_bytes = 16 << 20;
    Ok((command, out, binary_sha256))
}

struct EvidenceWriter {
    work: PathBuf,
    root: PathBuf,
    used: usize,
    views: Vec<ViewEvidence>,
}

impl EvidenceWriter {
    fn new(work: &Path) -> anyhow::Result<Self> {
        let root = work.join("registry-capture/evidence");
        fs::create_dir(&root)?;
        Ok(Self {
            work: work.to_path_buf(),
            root,
            used: 0,
            views: Vec::new(),
        })
    }
    fn save(
        &mut self,
        name: &str,
        raw: &[u8],
        limit: usize,
    ) -> anyhow::Result<RegistryEvidenceFile> {
        ensure!(
            !raw.is_empty()
                && raw.len() <= limit
                && raw.len() <= MAX_EVIDENCE.saturating_sub(self.used),
            "package evidence exceeds its byte budget"
        );
        let dest = self.root.join(name);
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)?
            .write_all(raw)?;
        self.used += raw.len();
        Ok(RegistryEvidenceFile {
            path: dest
                .strip_prefix(&self.work)?
                .to_str()
                .context("evidence path is not UTF-8")?
                .into(),
            sha256: qed_core::sha256_hex(raw),
            bytes: raw.len() as u64,
        })
    }
    fn save_view(
        &mut self,
        view: &BoundObservation,
        observer: Observer,
        mode: Mode,
        target: &str,
        step: u32,
        index: usize,
    ) -> anyhow::Result<()> {
        let raw = canonical::to_vec_of(view)?;
        let file = self.save(
            &format!("{}-{index}.json", observer_label(observer)),
            &raw,
            MAX_VIEW_BYTES,
        )?;
        self.views.push(ViewEvidence {
            target: target.into(),
            mode,
            observer,
            step,
            file,
        });
        Ok(())
    }
}

struct BatchOutput {
    observer: Observer,
    root: PathBuf,
    step: u32,
}

fn check_batch_roster(root: &Path, modules: usize) -> anyhow::Result<()> {
    crate::package_build::directory(root)?;
    let mut expected: BTreeSet<_> = (0..modules).map(|i| format!("{i}.json")).collect();
    expected.insert("fresh.json".into());
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("non-UTF-8 observer output name"))?;
        ensure!(
            entry.file_type()?.is_file() && expected.remove(&name),
            "unexpected observer output entry"
        );
    }
    ensure!(
        expected.is_empty(),
        "observer output is missing a selected report"
    );
    Ok(())
}

fn read_batch_report(root: &Path, name: &str) -> anyhow::Result<import_observation::Observation> {
    let raw = lake_capture::read_frozen_report(&root.join(name), root, MAX_RAW_VIEW_BYTES)?;
    import_observation::parse(&raw)
}

struct ViewInputs<'a> {
    toolchain: &'a Path,
    toolchain_manifest: &'a qed_core::package::ToolchainManifest,
    toolchain_manifest_sha256: &'a str,
    source_tree: &'a qed_core::package::SourceTree,
}

#[allow(clippy::too_many_arguments)]
fn read_views(
    spec: ViewInputs<'_>,
    lib: &Path,
    root: &Path,
    modules: &[String],
    outputs: &[BatchOutput],
    steps: &[StepRecord],
    writer: &mut EvidenceWriter,
) -> anyhow::Result<(
    Vec<OrdinaryModuleProjection>,
    Vec<ObservedModuleDeclarations>,
)> {
    let mut projections = Vec::new();
    let mut declarations = Vec::new();
    let tc = spec.toolchain.join("lib/lean");
    let module_roots = [
        Root {
            path: tc.clone(),
            role: RootRole::Toolchain,
        },
        Root {
            path: lib.to_path_buf(),
            role: RootRole::Solution,
        },
    ];
    let fresh_roots = [
        module_roots[0].clone(),
        module_roots[1].clone(),
        Root {
            path: root.to_path_buf(),
            role: RootRole::Synthetic,
        },
    ];
    let mut lean_fresh = None;
    let mut fresh_hashes = import_observation::FrozenImportHashes::new(
        spec.toolchain,
        spec.toolchain_manifest,
        spec.toolchain_manifest_sha256,
        &fresh_roots,
    )?;
    let mut module_hashes = import_observation::FrozenImportHashes::new(
        spec.toolchain,
        spec.toolchain_manifest,
        spec.toolchain_manifest_sha256,
        &module_roots,
    )?;
    for output in outputs {
        check_batch_roster(&output.root, modules.len())?;
        let fresh = fresh_hashes.bind(
            read_batch_report(&output.root, "fresh.json")?,
            Mode::Fresh,
            ROOT_MODULE,
            output.observer,
        )?;
        dependency_capture::check_fresh_targets(&fresh, modules, steps)?;
        writer.save_view(
            &fresh,
            output.observer,
            Mode::Fresh,
            ROOT_MODULE,
            output.step,
            modules.len(),
        )?;
        if output.observer == Observer::Lean {
            let observed: BTreeSet<_> = fresh
                .observation
                .modules
                .iter()
                .filter(|m| {
                    fresh
                        .parts
                        .iter()
                        .any(|p| p.role == RootRole::Solution && p.region == m.oleans[0])
                })
                .map(|m| m.module.as_str())
                .collect();
            ensure!(
                observed
                    .iter()
                    .copied()
                    .eq(modules.iter().map(String::as_str)),
                "fresh package view has a different own module roster"
            );
            for module in modules {
                let row = fresh
                    .observation
                    .modules
                    .iter()
                    .find(|m| &m.module == module)
                    .context("own module is missing from fresh observation")?;
                declarations.push(ObservedModuleDeclarations {
                    module: module.clone(),
                    names: row
                        .run_declared_names
                        .clone()
                        .context("own declaration inventory missing")?,
                });
            }
            lean_fresh = Some(fresh.clone());
        } else {
            let mut normalized = fresh.clone();
            normalized.observation.schema = import_observation::SCHEMA.into();
            normalized.observation.lean4lean_commit = None;
            normalized.observation.finalized_main_module = None;
            ensure!(
                lean_fresh.as_ref() == Some(&normalized),
                "the two full fresh package observations differ"
            );
        }
        for (index, module) in modules.iter().enumerate() {
            let bound = module_hashes.bind(
                read_batch_report(&output.root, &format!("{index}.json"))?,
                Mode::Module,
                module,
                output.observer,
            )?;
            crate::import_coverage::check_package_ordinary_coverage(
                &fresh,
                &bound,
                output.observer,
            )
            .map_err(anyhow::Error::msg)?;
            writer.save_view(
                &bound,
                output.observer,
                Mode::Module,
                module,
                output.step,
                index,
            )?;
            if output.observer == Observer::Lean {
                let path = crate::spec::module_path(module)?;
                let source_sha256 = spec
                    .source_tree
                    .entries
                    .iter()
                    .find_map(|e| match e {
                        SourceTreeEntry::File {
                            path: p, sha256, ..
                        } if p == &path => Some(sha256.as_str()),
                        _ => None,
                    })
                    .context("module has no root-relative selected source")?;
                let projection = project_ordinary_module(
                    &bound,
                    module,
                    source_sha256,
                    &OrdinaryPackageViewBindings {
                        toolchain_manifest_sha256: spec.toolchain_manifest_sha256,
                        toolchain_modules: spec.toolchain_manifest.modules(),
                        local_root_index: 1,
                        dependency: None,
                    },
                )?;
                let bytes = projection.normalized_view().len();
                ensure!(
                    bytes <= MAX_EVIDENCE.saturating_sub(writer.used),
                    "package evidence exceeds its cumulative byte budget"
                );
                writer.used += bytes;
                projections.push(projection);
            }
        }
    }
    ensure!(
        lean_fresh.is_some() && outputs.len() == 2 && projections.len() == modules.len(),
        "required measured package views missing"
    );
    Ok((projections, declarations))
}

/// The stock transport is not proof evidence until an independently isolated
/// restoration has produced precisely the bytes the ordinary kernels checked.
async fn check_archive_restoration(
    rec: &mut Recorder<'_>,
    ctx: &Context<'_>,
    area: &Path,
    assembled: &AssembledPackage,
) -> anyhow::Result<ArchiveReadback> {
    let plan = {
        let area = area.to_owned();
        let cache = ctx.work.join("lake-cache");
        let tc = ctx.env.toolchain_dir.clone();
        let transport = assembled.capture.transport.clone();
        tokio::task::spawn_blocking(move || RestorePlan::prepare(&area, &cache, &tc, &transport))
            .await??
    };
    let binary_sha256 = super::tool_sha256(&plan.leantar);
    ensure!(
        qed_core::module::is_sha256(&binary_sha256),
        "pinned leantar digest missing"
    );
    let command = plan.bind_command(ctx.base_cmd(vec![], Path::new("/tmp")));
    let mut ran = rec
        .run(
            rec.next_idx(),
            "measure:registry-lake-archive-readback",
            StepKind::Analyze,
            command,
            false,
            classify_export,
            BTreeMap::from([("binary_sha256".into(), json!(binary_sha256))]),
        )
        .await;
    let result = async {
        isolated_ok(&ran.record, &ctx.executor.image())?;
        let transport = assembled.capture.transport.clone();
        let modules = assembled.capture.modules.clone();
        let report = tokio::task::spawn_blocking(move || {
            measure_restored(&plan.root, &plan.cache, &transport, &modules)
        })
        .await??;
        report.validate(&assembled.manifest, &assembled.capture.transport)?;
        Ok::<_, anyhow::Error>(report)
    }
    .await;
    match &result {
        Ok(report) => {
            ran.record
                .outputs
                .insert("archive_readback_sha256".into(), json!(report.digest()?));
        }
        Err(error) => {
            ran.record.verdict = StepVerdict::Fault;
            ran.record.reason = format!("archive restoration was not eligible: {error:#}")
                .replace(&ctx.work.display().to_string(), "/work");
        }
    }
    rec.announce(&ran.record).await;
    rec.record(ran.record);
    result
}

/// Called only after all ordinary project kernels completed. Run the two measured
/// observer batches and pinned native Lake hash helper in read-only steps.
#[allow(clippy::too_many_arguments)]
pub(super) async fn capture(
    rec: &mut Recorder<'_>,
    ctx: &Context<'_>,
    spec: RegistryBuildSpec<'_>,
    plan: &RegistryBuildPlan,
    project: &Path,
    modules: &[String],
    root: &Path,
    export: &Path,
) -> anyhow::Result<RegistryPackageCapture> {
    completed(ctx, modules, &rec.steps)?;
    ensure!(
        root == ctx.work.join("root") && project == ctx.work.join("source"),
        "registry capture roots differ from the verified build"
    );
    let area = ctx.work.join("registry-capture");
    fs::create_dir(&area)?;
    let lib = project.join(".lake/build/lib/lean");
    let mut outputs = Vec::new();
    for observer in [Observer::Lean, Observer::Lean4Lean] {
        let (command, path, binary_sha256) = observer_batch(ctx, &lib, root, modules, observer)?;
        let (_, idx) = rec
            .exec(
                &format!("observe:registry-package:{}", observer_label(observer)),
                StepKind::Analyze,
                command,
                false,
                classify_export,
                BTreeMap::from([
                    ("binary_sha256".into(), json!(binary_sha256)),
                    ("modules".into(), json!(modules)),
                ]),
            )
            .await;
        isolated_ok(&rec.steps[idx as usize], &ctx.executor.image())?;
        outputs.push(BatchOutput {
            observer,
            root: path,
            step: idx,
        });
    }
    let (measured, hashes_plan) = {
        let project = project.to_path_buf();
        let cache = ctx.work.join("lake-cache");
        let mapping = plan.mapping_path().to_path_buf();
        let modules = modules.to_vec();
        let hash_work = area.join("hash");
        let tc = ctx.env.toolchain_dir.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let measured = lake_capture::measure(&project, &cache, &mapping, &modules)?;
            fs::create_dir(&hash_work)?;
            let hashes = StockHashPlan::prepare(&hash_work, &project, &tc, &measured)?;
            Ok((measured, hashes))
        })
        .await??
    };
    let (outcome, idx) = rec
        .exec(
            "measure:registry-lake-file-hashes",
            StepKind::Analyze,
            hashes_plan.command().clone(),
            false,
            classify_export,
            BTreeMap::new(),
        )
        .await;
    isolated_ok(&rec.steps[idx as usize], &ctx.executor.image())?;
    let hashes = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let hashes = hashes_plan.finish(&outcome, &measured)?;
        Ok((hashes, measured))
    })
    .await??;
    let (stock, measured) = hashes;
    // Use owned bounded descriptors for blocking observation binding. The raw
    // views are streamed one at a time to evidence files rather than held in a Vec.
    let mut writer = EvidenceWriter::new(&ctx.work)?;
    let (projections, observed, mut writer) = {
        let toolchain = spec.toolchain.to_path_buf();
        let manifest = spec.toolchain_manifest.clone();
        let manifest_sha256 = spec.inputs.toolchain_manifest_sha256.clone();
        let source = spec.source_tree.clone();
        let root = root.to_path_buf();
        let modules = modules.to_vec();
        let steps = rec.steps.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let inputs = ViewInputs {
                toolchain: &toolchain,
                toolchain_manifest: &manifest,
                toolchain_manifest_sha256: &manifest_sha256,
                source_tree: &source,
            };
            let (projections, observed) =
                read_views(inputs, &lib, &root, &modules, &outputs, &steps, &mut writer)?;
            Ok((projections, observed, writer))
        })
        .await??
    };
    let axioms = {
        let turn = super::export_reads().await;
        let limits = crate::export::Limits {
            max_bytes: ctx.limits.max_bytes.min(MAX_CAPTURE_EXPORT_BYTES),
            ..ctx.limits
        };
        let parsed = super::read_export(export, limits, &turn).map_err(anyhow::Error::msg)?;
        ensure!(
            parsed.sha256 == digest_output(step(&rec.steps, "analyze")?, "project_export_sha256")?,
            "package axiom evidence differs from the analyzed and replayed export"
        );
        checked_package_declarations(&parsed, modules, &observed).map_err(anyhow::Error::msg)?
    };
    let layout = Layout {
        version: REGISTRY_LAYOUT_V1.into(),
        module_roots: modules
            .iter()
            .map(|m| m.split('.').next().unwrap_or_default().to_string())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
    };
    let assembled = package_producer::assemble(
        spec.inputs.clone(),
        spec.source_tree,
        layout,
        projections,
        measured,
        stock,
    )?;
    let transport_sha256 = assembled
        .capture
        .transport
        .digest(&assembled.manifest_sha256, &assembled.capture.mapping)?;
    let archive_readback = check_archive_restoration(rec, ctx, &area, &assembled).await?;
    let report = CoverageReport {
        schema: "qed.registry-package-coverage/v2",
        package_manifest_sha256: assembled.manifest_sha256.clone(),
        lake_transport_sha256: transport_sha256.clone(),
        build_key: plan.build_key().into(),
        source_lock_sha256: plan.source_lock_sha256().into(),
        toolchain_manifest_sha256: spec.inputs.toolchain_manifest_sha256.clone(),
        build_profile_sha256: spec.inputs.build_profile_sha256.clone(),
        root_olean_sha256: digest_output(step(&rec.steps, "check:modules")?, "root_olean_sha256")?,
        root_olean_bytes: step(&rec.steps, "check:modules")?
            .outputs
            .get("root_olean_bytes")
            .and_then(serde_json::Value::as_u64)
            .context("checked root length missing")?,
        run_id: ctx.run_id.clone(),
        image: ctx.executor.image(),
        views: std::mem::take(&mut writer.views),
        axioms,
        archive_readback,
        preceding_step_sha256: rec
            .steps
            .iter()
            .map(canonical::sha256_of_serializable)
            .collect::<Result<_, _>>()?,
    };
    let raw = canonical::to_vec_of(&report)?;
    let coverage = writer.save("coverage.json", &raw, MAX_REPORT_BYTES)?;
    let synthetic_root = RegistryEvidenceFile {
        path: "root/QedRoot.olean".into(),
        sha256: report.root_olean_sha256.clone(),
        bytes: report.root_olean_bytes,
    };
    let view_files = report.views.into_iter().map(|v| v.file).collect();
    Ok(RegistryPackageCapture {
        assembled,
        source_tree: spec.source_tree.clone(),
        toolchain_manifest: spec.toolchain_manifest.clone(),
        build_profile: spec.build_profile.clone(),
        synthetic_root,
        coverage,
        transport_sha256,
        view_files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observer_output_roster_is_exact_and_plain() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::write(root.join("0.json"), b"{}").unwrap();
        fs::write(root.join("fresh.json"), b"{}").unwrap();
        check_batch_roster(&root, 1).unwrap();
        assert!(check_batch_roster(&root, 2).is_err());
        fs::write(root.join("extra.json"), b"{}").unwrap();
        assert!(check_batch_roster(&root, 1).is_err());
        fs::remove_file(root.join("extra.json")).unwrap();
        fs::remove_file(root.join("fresh.json")).unwrap();
        std::os::unix::fs::symlink(root.join("0.json"), root.join("fresh.json")).unwrap();
        assert!(check_batch_roster(&root, 1).is_err());
        assert!(read_batch_report(&root, "fresh.json").is_err());
    }
}
