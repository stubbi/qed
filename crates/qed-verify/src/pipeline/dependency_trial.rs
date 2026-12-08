//! Exact private, per-run dependency trial. A fresh proof is always built and exported.
//! Only the two measured counted kernel replay modes can differ.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context as _, ensure};
use qed_core::{
    attestation::{RESEARCH_DEPENDENCY_SCHEMA, ResearchDependencyEvidence},
    canonical,
    log::VerifiedInclusion,
    module,
    run::{RunResult, StepKind, StepRecord, StepVerdict},
};
use serde::Serialize;
use serde_json::{Value, json};

use super::{
    Context, Recorder,
    dependency_capture::{BaseReport, MeasuredView, check_advisory, isolated_ok, observe_view_at},
    export_reads, module_commands, read_export, tool_sha256,
};
use crate::{
    dependency_coverage::{
        BaseAxiomEvidence, ObservedModuleDeclarations, checked_base_declarations,
    },
    env::{KernelInput, ROOT_MODULE},
    export::Limits,
    import_coverage::check_covered_imports,
    import_observation::{Mode, Observer, Root, RootRole},
    spec::{PairSpec, SUBMISSION, module_path},
};

pub const TRIAL_REPORT_STEP: &str = "capture:dependency-trial";
const COVERAGE_STEP: &str = "check:dependency-coverage";
pub(super) const OBSERVATION_STEPS: u32 = 5;
const MAX_REPORT_BYTES: usize = 32 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyTrialMode {
    Full,
    Incremental,
}

/// Created by the worker only after exact, authorized signed base evidence and immutable
/// materialization have passed. This is not a request-controlled profile or a public package.
pub struct DependencyTrial<'a> {
    pub mode: DependencyTrialMode,
    pub base: &'a BaseReport,
    pub dependency_root: &'a Path,
    pub base_verification: &'a str,
    pub bundle_sha256: &'a str,
    pub base_check_report_sha256: &'a str,
    pub inclusion: &'a VerifiedInclusion,
}

impl DependencyTrial<'_> {
    pub(super) fn check_context(&self, ctx: &Context<'_>, spec: &PairSpec) -> anyhow::Result<()> {
        let env = ctx.env;
        ensure!(
            ctx.runner == "qed"
                && ctx.operated_by == "qed"
                && ctx.executor.sandbox() == "job:gvisor-qed"
                && ctx.executor.image() == self.base.image
                && ctx.modules.is_none()
                && !ctx.allow_shared_module_replay
                && !ctx.replay_memory_canary
                && !ctx.comparator_derive_canary
                && !ctx.pair_readers_prestage_canary
                && !ctx.stage_codec_canary
                && !ctx.warm_placement_canary
                && spec.source == "verification-requests"
                && spec.challenge.len() == 1
                && env.id == "v4.33.1-core"
                && env.packages.is_empty()
                && env.lean_path == [self.dependency_root.to_path_buf()]
                && self.dependency_root == ctx.work.join("verified-deps")
                && self.base.bundle.reference_sha256 == ctx.reference_sha256
                && canonical::sha256_of_serializable(&self.base.bundle)? == self.bundle_sha256
                && canonical::sha256_of_serializable(self.base)? == self.base_check_report_sha256,
            "selected private dependency trial context differs from the admitted base"
        );
        let expected = match self.mode {
            DependencyTrialMode::Full => KernelInput::Fresh,
            DependencyTrialMode::Incremental => KernelInput::Module,
        };
        let profile = match self.mode {
            DependencyTrialMode::Full => "v4.33-fresh+v4.36-advisory",
            DependencyTrialMode::Incremental => "v4.33-module-replay+v4.36-advisory",
        };
        ensure!(
            env.kernel_profile == profile
                && env.kernels.len() == 7
                && env.kernels.iter().filter(|k| k.counts).count() == 2
                && env
                    .kernels
                    .iter()
                    .filter(|k| k.counts)
                    .all(|k| k.input == expected)
                && env
                    .kernels
                    .iter()
                    .filter(|k| !k.counts)
                    .all(|k| k.input == KernelInput::Export),
            "selected dependency trial changed the required kernel set or qualified mode"
        );
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct TrialViews {
    pub records: Vec<StepRecord>,
    pub measures: Vec<MeasuredView>,
    pub covered: bool,
}

fn roots(
    ctx: &Context<'_>,
    trial: &DependencyTrial<'_>,
    lean_path: &str,
) -> anyhow::Result<Vec<Root>> {
    let expected = [
        Root {
            path: trial.dependency_root.to_path_buf(),
            role: RootRole::Dependency,
        },
        Root {
            path: ctx.env.toolchain_dir.join("lib/lean"),
            role: RootRole::Toolchain,
        },
        Root {
            path: ctx.work.join("sealed/solution"),
            role: RootRole::Solution,
        },
        Root {
            path: ctx.work.join("sealed/challenge"),
            role: RootRole::Challenge,
        },
    ];
    ensure!(
        expected
            .iter()
            .map(|r| r.path.display().to_string())
            .collect::<Vec<_>>()
            .join(":")
            == lean_path,
        "trial observer path does not match the actual counted module path"
    );
    Ok(expected.to_vec())
}

fn lookup<'a>(steps: &'a [StepRecord], name: &str) -> anyhow::Result<&'a StepRecord> {
    let mut found = steps.iter().filter(|s| s.name == name);
    let result = found
        .next()
        .with_context(|| format!("required step {name} missing"))?;
    ensure!(found.next().is_none(), "required step {name} repeated");
    Ok(result)
}

fn sealed_part<'a>(s: &'a StepRecord, image: &str) -> anyhow::Result<&'a str> {
    isolated_ok(s, image)?;
    ensure!(
        s.kind == StepKind::Build
            && s.counts
            && s.verdict == StepVerdict::Ok
            && s.sandbox == "job:gvisor-qed"
            && s.exit_code == Some(0)
            && !s.outputs.contains_key(module::REUSED_FROM)
            && !s.outputs.contains_key(module::REUSED_VERIFICATION)
            && !s.outputs.contains_key(module::UNSEALED_PARTS),
        "trial proof module was not freshly built and sealed"
    );
    s.outputs
        .get("olean_sha256")
        .and_then(Value::as_str)
        .filter(|s| module::is_sha256(s))
        .context("trial proof module has no sealed compiled digest")
}

fn measure_for<'a>(
    views: &'a [MeasuredView],
    observer: Observer,
    module: &str,
) -> anyhow::Result<&'a MeasuredView> {
    let mut found = views
        .iter()
        .filter(|v| v.observer == observer && v.view.observation.target == module);
    let view = found.next().context("required trial import view missing")?;
    ensure!(
        found.next().is_none(),
        "required trial import view repeated"
    );
    Ok(view)
}

fn verify_coverage(
    trial: &DependencyTrial<'_>,
    spec: &PairSpec,
    views: &[MeasuredView],
    challenge: &StepRecord,
    solution: &StepRecord,
) -> anyhow::Result<()> {
    let target = &spec.challenge[0].module;
    ensure!(
        views.len() == 4,
        "not every counted kernel's exact module view was measured"
    );
    let challenge_sha = sealed_part(challenge, &trial.base.image)?;
    let solution_sha = sealed_part(solution, &trial.base.image)?;
    for observer in [Observer::Lean, Observer::Lean4Lean] {
        let challenge_view = &measure_for(views, observer, target)?.view;
        let solution_view = &measure_for(views, observer, SUBMISSION)?.view;
        let challenge_part = challenge_view
            .parts
            .last()
            .context("fresh challenge part missing")?;
        let solution_part = solution_view
            .parts
            .last()
            .context("fresh solution part missing")?;
        ensure!(
            challenge_part.role == RootRole::Challenge
                && challenge_part.sha256 == challenge_sha
                && challenge_part.region.path == module_path(target)?.replace(".lean", ".olean")
                && solution_part.role == RootRole::Solution
                && solution_part.sha256 == solution_sha
                && solution_part.region.path == "QedSubmission.olean",
            "measured trial module differs from its freshly sealed build"
        );
        let base = trial.base.fresh_for(observer)?;
        check_covered_imports(base, challenge_view, None, observer).map_err(anyhow::Error::msg)?;
        check_covered_imports(base, solution_view, Some(challenge_view), observer)
            .map_err(anyhow::Error::msg)?;
    }
    // Both actual module readers must identify the same new declaration inventory.
    for name in [target.as_str(), SUBMISSION] {
        let lean = &measure_for(views, Observer::Lean, name)?.view.observation;
        let l4 = &measure_for(views, Observer::Lean4Lean, name)?
            .view
            .observation;
        ensure!(
            lean.target_run_declared_names == l4.target_run_declared_names
                && lean.direct_imports == l4.direct_imports
                && lean.target_loaded_oleans == l4.target_loaded_oleans,
            "counted kernels' ordinary proof inputs differ"
        );
    }
    Ok(())
}

/// The private trial cannot dispatch a reduced replay until all four actual ordinary views
/// were observed and matched to earlier full coverage. Full comparison runs do the same work.
#[allow(clippy::too_many_arguments)]
pub(super) async fn observe(
    rec: &Recorder<'_>,
    ctx: &Context<'_>,
    trial: &DependencyTrial<'_>,
    spec: &PairSpec,
    first: u32,
    blocked: bool,
    lean_path: &str,
    solution: &StepRecord,
) -> TrialViews {
    let target = spec.challenge[0].module.as_str();
    let inputs = [
        (Observer::Lean, target),
        (Observer::Lean, SUBMISSION),
        (Observer::Lean4Lean, target),
        (Observer::Lean4Lean, SUBMISSION),
    ];
    let mut result = TrialViews::default();
    let roots = roots(ctx, trial, lean_path);
    if blocked || roots.is_err() {
        for (i, (observer, target)) in inputs.iter().enumerate() {
            let kernel = if *observer == Observer::Lean {
                "lean"
            } else {
                "lean4lean"
            };
            result.records.push(
                rec.skipped_at(
                    first + i as u32,
                    &format!("observe:dependency-view:{kernel}:{target}"),
                    StepKind::Analyze,
                    true,
                    "an earlier step prevented the exact private observation",
                )
                .await,
            );
        }
        result.records.push(
            rec.unrun_at(
                first + 4,
                COVERAGE_STEP,
                StepKind::Analyze,
                true,
                StepVerdict::Fault,
                "the private dependency import views were not established",
            )
            .await,
        );
        return result;
    }
    let Ok(roots) = roots else {
        return result;
    };
    let observed = futures::future::join_all(inputs.into_iter().enumerate().map(
        |(i, (observer, target))| {
            observe_view_at(
                rec,
                ctx,
                first + i as u32,
                &roots,
                Mode::Module,
                target,
                observer,
            )
        },
    ))
    .await;
    for (record, view) in observed {
        result.records.push(record);
        if let Ok(view) = view {
            result.measures.push(view);
        }
    }
    let checked = (|| {
        let challenge = lookup(
            &rec.steps,
            &format!("{}{}", module::BUILD_STEP_PREFIX, target),
        )?;
        verify_coverage(trial, spec, &result.measures, challenge, solution)
    })();
    result.covered = checked.is_ok();
    result.records.push(
        rec.trusted_at(
            first + 4,
            COVERAGE_STEP,
            StepKind::Analyze,
            vec!["qed-verify".into(), "check-dependency-coverage".into()],
            |_| match checked {
                Ok(()) => (
                    StepVerdict::Ok,
                    String::new(),
                    BTreeMap::from([
                        ("bundle_sha256".into(), json!(trial.bundle_sha256)),
                        (
                            "base_check_report_sha256".into(),
                            json!(trial.base_check_report_sha256),
                        ),
                        ("mode".into(), json!(trial.mode)),
                    ]),
                ),
                Err(err) => (
                    StepVerdict::Fault,
                    format!("dependency import coverage was not established: {err:#}"),
                    BTreeMap::new(),
                ),
            },
        )
        .await,
    );
    result
}

fn check_kernels(
    ctx: &Context<'_>,
    trial: &DependencyTrial<'_>,
    spec: &PairSpec,
    steps: &[StepRecord],
) -> anyhow::Result<()> {
    let modules = vec![spec.challenge[0].module.clone(), SUBMISSION.into()];
    for name in ["export:challenge", "export:solution", "check:modules"] {
        isolated_ok(lookup(steps, name)?, &trial.base.image)?;
    }
    let check = lookup(steps, "check:modules")?;
    ensure!(
        check.verdict == StepVerdict::Ok
            && check.counts
            && check.exit_code == Some(0)
            && check.sandbox == "job:gvisor-qed"
            && check.image == trial.base.image,
        "trial module check did not complete"
    );
    let tool = ctx
        .env
        .module_check
        .as_ref()
        .context("trial module checker missing")?;
    let mut expected = vec![tool.display().to_string()];
    if trial.mode == DependencyTrialMode::Full {
        expected.extend(["--root".into(), "/work/root/QedRoot.olean".into()]);
        ensure!(
            check
                .outputs
                .get("root_olean_sha256")
                .and_then(Value::as_str)
                .is_some_and(module::is_sha256)
                && check.outputs.get("root_imports") == Some(&json!(modules)),
            "full trial root evidence missing"
        );
    }
    expected.extend(modules.iter().cloned());
    ensure!(
        check.command == expected,
        "trial module check command differs"
    );
    for k in &ctx.env.kernels {
        let s = lookup(steps, &format!("kernel:{}", k.name))?;
        isolated_ok(s, &trial.base.image)?;
        let binary = k.argv.first().context("kernel binary missing")?;
        ensure!(
            s.kind == StepKind::Kernel
                && s.counts == k.counts
                && s.verdict == StepVerdict::Ok
                && s.exit_code == Some(0)
                && s.signal.is_none()
                && s.image == trial.base.image
                && s.sandbox == "job:gvisor-qed"
                && s.outputs.get("binary_sha256").and_then(Value::as_str)
                    == Some(&tool_sha256(Path::new(binary))),
            "trial kernel {} did not complete with the recorded pinned binary",
            k.name
        );
        if k.counts {
            match trial.mode {
                DependencyTrialMode::Full => ensure!(
                    s.command == [binary.clone(), "--fresh".into(), ROOT_MODULE.into()]
                        && s.outputs.get("input").and_then(Value::as_str) == Some("fresh"),
                    "full comparison did not replay the fresh root"
                ),
                DependencyTrialMode::Incremental => {
                    let expected = module_commands(k, &modules, false)?;
                    ensure!(
                        s.command == expected
                            && s.outputs.get("input").and_then(Value::as_str) == Some("module")
                            && s.outputs.get("module_replay_mode").and_then(Value::as_str)
                                == Some("per-module"),
                        "new ordinary modules were not replayed separately"
                    );
                }
            }
        } else {
            check_advisory(ctx.env, k, steps, s)?;
        }
    }
    if ctx.env.comparator.is_some() {
        let comparator = lookup(steps, "compare:comparator")?;
        ensure!(
            matches!(
                comparator.verdict,
                StepVerdict::Ok | StepVerdict::NotApplicable
            ),
            "trial comparator did not complete"
        );
        if comparator.verdict == StepVerdict::Ok {
            isolated_ok(comparator, &trial.base.image)?;
        }
    }
    Ok(())
}

async fn proof_axioms(
    ctx: &Context<'_>,
    spec: &PairSpec,
    views: &[MeasuredView],
    steps: &[StepRecord],
    exports: [&Path; 2],
) -> anyhow::Result<Vec<BaseAxiomEvidence>> {
    let turn = export_reads().await;
    let limits = Limits {
        max_bytes: ctx.limits.max_bytes.min(64 << 20),
        max_line_bytes: ctx.limits.max_line_bytes,
    };
    let mut evidence = Vec::new();
    for (name, role, export_path) in [
        (spec.challenge[0].module.as_str(), "challenge", exports[0]),
        (SUBMISSION, "solution", exports[1]),
    ] {
        let observed = &measure_for(views, Observer::Lean, name)?.view.observation;
        let inventory = ObservedModuleDeclarations {
            module: name.into(),
            names: observed
                .target_run_declared_names
                .clone()
                .context("fresh declaration inventory missing")?,
        };
        let export = read_export(export_path, limits, &turn).map_err(anyhow::Error::msg)?;
        let bound = checked_base_declarations(&export, &[name.into()], &[inventory])
            .map_err(anyhow::Error::msg)?;
        let key = format!("{role}_export_sha256");
        ensure!(
            lookup(steps, "analyze")?
                .outputs
                .get(&key)
                .and_then(Value::as_str)
                == Some(&bound.export_sha256),
            "fresh declaration report does not bind the analyzed export"
        );
        evidence.push(bound);
    }
    Ok(evidence)
}

#[derive(Serialize)]
struct TrialReport<'a> {
    schema: &'static str,
    mode: DependencyTrialMode,
    run_id: &'a str,
    input_sha256: String,
    base_verification: &'a str,
    bundle_sha256: &'a str,
    base_check_report_sha256: &'a str,
    base_inclusion: &'a VerifiedInclusion,
    completed: bool,
    reason: &'a str,
    views: &'a [MeasuredView],
    fresh_declarations: Vec<BaseAxiomEvidence>,
    preceding_step_sha256: Vec<String>,
}

/// Seal the actual private trial report. A selected run always returns a separately computed
/// evidence marker, even when the recorded outcome is a fault; an absent report cannot pass.
pub(super) async fn finish(
    rec: &mut Recorder<'_>,
    ctx: &Context<'_>,
    trial: &DependencyTrial<'_>,
    spec: &PairSpec,
    views: TrialViews,
    exports: [&Path; 2],
) -> anyhow::Result<ResearchDependencyEvidence> {
    let checked = async {
        ensure!(
            views.covered && RunResult::of_steps(&rec.steps) == RunResult::Pass,
            "the selected private trial did not complete its required checks"
        );
        check_kernels(ctx, trial, spec, &rec.steps)?;
        proof_axioms(ctx, spec, &views.measures, &rec.steps, exports).await
    }
    .await;
    let (completed, reason, fresh_declarations) = match checked {
        Ok(evidence) => (true, String::new(), evidence),
        Err(err) => (false, format!("{err:#}"), Vec::new()),
    };
    let report = TrialReport {
        schema: "qed.ordinary-pair-dependency-trial/v1",
        mode: trial.mode,
        run_id: &ctx.run_id,
        input_sha256: spec.replay_input_sha256()?,
        base_verification: trial.base_verification,
        bundle_sha256: trial.bundle_sha256,
        base_check_report_sha256: trial.base_check_report_sha256,
        base_inclusion: trial.inclusion,
        completed,
        reason: &reason,
        views: &views.measures,
        fresh_declarations,
        preceding_step_sha256: rec
            .steps
            .iter()
            .map(canonical::sha256_of_serializable)
            .collect::<Result<Vec<_>, _>>()?,
    };
    let bytes = canonical::to_vec_of(&report)?;
    ensure!(
        bytes.len() <= MAX_REPORT_BYTES,
        "private trial report exceeds its size bound"
    );
    let report_bytes = bytes.len();
    let check_report_sha256 = qed_core::sha256_hex(&bytes);
    ensure!(
        ctx.blobs.put(bytes).await? == check_report_sha256,
        "private trial report blob digest differs"
    );
    let evidence = ResearchDependencyEvidence {
        schema: RESEARCH_DEPENDENCY_SCHEMA.into(),
        bundle_sha256: trial.bundle_sha256.into(),
        check_report_sha256,
    };
    rec.trusted(
        TRIAL_REPORT_STEP,
        StepKind::Analyze,
        vec!["qed-verify".into(), "capture-dependency-trial".into()],
        |_| {
            (
                if completed {
                    StepVerdict::Ok
                } else {
                    StepVerdict::Fault
                },
                reason,
                BTreeMap::from([
                    ("bundle_sha256".into(), json!(evidence.bundle_sha256)),
                    (
                        "base_check_report_sha256".into(),
                        json!(trial.base_check_report_sha256),
                    ),
                    (
                        "check_report_sha256".into(),
                        json!(evidence.check_report_sha256),
                    ),
                    ("check_report_bytes".into(), json!(report_bytes)),
                    ("base_verification".into(), json!(trial.base_verification)),
                    ("mode".into(), json!(trial.mode)),
                    ("completed".into(), json!(completed)),
                ]),
            )
        },
    )
    .await;
    Ok(evidence)
}
