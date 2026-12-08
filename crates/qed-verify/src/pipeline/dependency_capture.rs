//! Full-fresh evidence capture for the operator-selected private ordinary pair base.
//! This records eligibility inputs. It grants no dependency admission by itself.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context as _, ensure};
use qed_core::{
    canonical, module,
    run::{RunResult, StepKind, StepRecord, StepVerdict},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    Context, Recorder, classify_export, export_reads, file_sha256, read_export, tool_sha256,
};
use crate::{
    dependency_coverage::{
        BaseAxiomEvidence, ObservedModuleDeclarations, checked_base_declarations,
    },
    env::{KernelInput, ROOT_MODULE},
    export::Limits,
    import_observation::{self, BoundObservation, Mode, Observer, Root, RootRole},
    spec::{PairSpec, SUBMISSION, module_path},
};

pub const BASE_CAPTURE_STEP: &str = "capture:dependency-base";
const BUNDLE_SCHEMA: &str = "qed.ordinary-pair-dependency-bundle/v1";
const REPORT_SCHEMA: &str = "qed.ordinary-pair-dependency-capture/v1";
const SANDBOX: &str = "job:gvisor-qed";
pub const MAX_REPORT_BYTES: usize = 32 << 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BasePart {
    pub module: String,
    pub path: String,
    pub source_sha256: String,
    pub module_key: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseBundle {
    pub schema: String,
    pub pair_input_sha256: String,
    pub environment_sha256: String,
    pub reference_sha256: String,
    pub parts: Vec<BasePart>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeasuredView {
    pub step: u32,
    pub observer: Observer,
    pub binary_sha256: String,
    pub view: BoundObservation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseReport {
    pub schema: String,
    pub bundle: BaseBundle,
    pub run_id: String,
    pub image: String,
    pub fresh: Vec<MeasuredView>,
    pub modules: Vec<MeasuredView>,
    pub axioms: BaseAxiomEvidence,
    /// Canonical hash of each preceding step, in record order. The attestation binds these
    /// actual invocations, including kernel outputs and executor evidence.
    pub preceding_step_sha256: Vec<String>,
}

impl BaseReport {
    pub fn parse(bytes: &[u8]) -> anyhow::Result<Self> {
        ensure!(
            bytes.len() <= MAX_REPORT_BYTES,
            "base coverage report exceeds its size bound"
        );
        let parsed: Self = serde_json::from_slice(bytes)?;
        ensure!(
            canonical::to_vec_of(&parsed)? == bytes,
            "base coverage report is not canonical"
        );
        Ok(parsed)
    }

    pub fn fresh_for(&self, observer: Observer) -> anyhow::Result<&BoundObservation> {
        let mut matches = self.fresh.iter().filter(|v| v.observer == observer);
        let found = matches
            .next()
            .context("required fresh observation missing")?;
        ensure!(
            matches.next().is_none(),
            "required fresh observation repeated"
        );
        Ok(&found.view)
    }

    /// Called only after the exact owner-scoped signed log inclusion has been checked. The
    /// selected report must be the one produced by that actual full-fresh QED verification.
    pub fn validate_against(
        &self,
        a: &qed_core::attestation::Attestation,
        env: &crate::env::Environment,
        reference_sha256: &str,
        bundle_sha256: &str,
        check_report_sha256: &str,
    ) -> anyhow::Result<()> {
        ensure!(
            self.schema == REPORT_SCHEMA
                && self.bundle.schema == BUNDLE_SCHEMA
                && self.bundle.parts.len() == 2
                && module::is_sha256(&self.bundle.pair_input_sha256)
                && self.bundle.environment_sha256 == canonical::sha256_of_serializable(env)?
                && self.bundle.reference_sha256 == reference_sha256
                && self.bundle.reference_sha256 == a.evidence.reference_sha256
                && a.environment.id == env.id
                && a.environment.images == env.images
                && a.environment.kernel_profile == env.kernel_profile
                && env.images.get("verify") == Some(&self.image)
                && self.run_id == a.run.run_id
                && a.run.runner == "qed"
                && a.run.operated_by == "qed"
                && a.claim.result == RunResult::Pass
                && a.research_dependency.is_none()
                && a.check_seal()
                && canonical::sha256_of_serializable(&self.bundle)? == bundle_sha256
                && canonical::sha256_of_serializable(self)? == check_report_sha256,
            "base report differs from the selected full-fresh signed verification"
        );
        let capture = step(&a.steps, BASE_CAPTURE_STEP)?;
        ensure!(
            capture.kind == StepKind::Analyze
                && capture.counts
                && capture.sandbox == "trusted"
                && capture.verdict == StepVerdict::Ok
                && capture.exit_code == Some(0)
                && digest_output(capture, "bundle_sha256")? == bundle_sha256
                && digest_output(capture, "check_report_sha256")? == check_report_sha256
                && capture.outputs.get("parts") == Some(&json!(self.bundle.parts))
                && capture
                    .outputs
                    .get("check_report_bytes")
                    .and_then(Value::as_u64)
                    == Some(canonical::to_vec_of(self)?.len() as u64),
            "base capture step does not bind the exact selected report"
        );
        let prior = a
            .steps
            .get(..capture.idx as usize)
            .context("base capture step index differs")?;
        ensure!(
            prior.len() == self.preceding_step_sha256.len()
                && prior
                    .iter()
                    .map(canonical::sha256_of_serializable)
                    .collect::<Result<Vec<_>, _>>()?
                    == self.preceding_step_sha256
                && a.steps.get(capture.idx as usize) == Some(capture),
            "base report does not bind its actual preceding step records"
        );
        let records = module::recordable(a);
        ensure!(
            records.len() == self.bundle.parts.len(),
            "base does not contain exactly the captured ordinary builds"
        );
        for (part, record) in self.bundle.parts.iter().zip(records) {
            ensure!(
                record.inputs.module == part.module
                    && record.inputs.source_sha256 == part.source_sha256
                    && record.key == part.module_key
                    && record.compiled_sha256 == part.sha256
                    && part.path == module_path(&part.module)?.replace(".lean", ".olean")
                    && part.bytes > 0,
                "base part identity differs from the sealed build record"
            );
        }
        ensure!(
            self.fresh.len() == 2
                && self.modules.len() == 4
                && self.axioms.export_sha256
                    == digest_output(step(prior, "analyze")?, "challenge_export_sha256")?
                && self
                    .axioms
                    .modules
                    .iter()
                    .map(|m| m.module.as_str())
                    .eq(self.bundle.parts.iter().map(|p| p.module.as_str())),
            "base report is missing its full views or declarations"
        );
        let mut observed_steps = BTreeSet::new();
        for view in self.fresh.iter().chain(&self.modules) {
            let s = prior
                .get(view.step as usize)
                .context("base observation step missing")?;
            ensure!(
                observed_steps.insert(view.step)
                    && s.idx == view.step
                    && s.name.starts_with("observe:dependency-view:")
                    && s.kind == StepKind::Analyze
                    && s.counts
                    && digest_output(s, "binary_sha256")? == view.binary_sha256
                    && digest_output(s, "bound_view_sha256")?
                        == canonical::sha256_of_serializable(&view.view)?,
                "base observation was not bound by its actual step"
            );
            isolated_ok(s, &self.image)?;
        }
        for observer in [Observer::Lean, Observer::Lean4Lean] {
            self.fresh_for(observer)?;
            for part in &self.bundle.parts {
                ensure!(
                    self.modules
                        .iter()
                        .filter(
                            |v| v.observer == observer && v.view.observation.target == part.module
                        )
                        .count()
                        == 1,
                    "base standalone observation missing or repeated"
                );
            }
        }
        Ok(())
    }
}

fn step<'a>(steps: &'a [StepRecord], name: &str) -> anyhow::Result<&'a StepRecord> {
    let mut matches = steps.iter().filter(|s| s.name == name);
    let found = matches
        .next()
        .with_context(|| format!("required step {name} is missing"))?;
    ensure!(matches.next().is_none(), "required step {name} is repeated");
    Ok(found)
}

fn digest_output(s: &StepRecord, key: &str) -> anyhow::Result<String> {
    let value = s
        .outputs
        .get(key)
        .and_then(Value::as_str)
        .filter(|v| module::is_sha256(v))
        .with_context(|| format!("{} did not record {key}", s.name))?;
    Ok(value.to_string())
}

fn isolated_ok(s: &StepRecord, image: &str) -> anyhow::Result<()> {
    ensure!(
        s.image == image
            && s.sandbox == SANDBOX
            && s.exit_code == Some(0)
            && s.signal.is_none()
            && s.verdict == StepVerdict::Ok,
        "required isolated step {} did not succeed in the exact image",
        s.name
    );
    Ok(())
}

fn check_build(s: &StepRecord, image: &str) -> anyhow::Result<()> {
    isolated_ok(s, image)?;
    ensure!(
        s.kind == StepKind::Build
            && s.counts
            && !s.outputs.contains_key(module::REUSED_FROM)
            && !s.outputs.contains_key(module::REUSED_VERIFICATION)
            && !s.outputs.contains_key(module::UNSEALED_PARTS),
        "base module build was not a fresh ordinary build"
    );
    digest_output(s, "olean_sha256")?;
    digest_output(s, module::MODULE_KEY)?;
    Ok(())
}

fn profile(ctx: &Context<'_>, spec: &PairSpec) -> anyhow::Result<String> {
    let env = ctx.env;
    ensure!(
        ctx.runner == "qed"
            && ctx.operated_by == "qed"
            && ctx.modules.is_none()
            && ctx.executor.sandbox() == SANDBOX
            && spec.source == "verification-requests"
            && spec.challenge.len() == 2
            && env.id == "v4.33.1-core"
            && env.toolchain == "leanprover/lean4:v4.33.1"
            && env.kernel_profile == "v4.33-fresh+v4.36-advisory"
            && env.packages.is_empty()
            && env.lean_path.is_empty(),
        "selected base run is outside the qualified ordinary core profile"
    );
    let image = env
        .images
        .get("verify")
        .context("base verifier image is not pinned")?;
    ensure!(
        image == &ctx.executor.image()
            && image
                .rsplit_once("@sha256:")
                .is_some_and(|(_, sha)| module::is_sha256(sha)),
        "base executor does not use the exact immutable verifier image"
    );
    let counted: BTreeSet<_> = env
        .kernels
        .iter()
        .filter(|k| k.counts)
        .map(|k| (k.name.as_str(), k.input))
        .collect::<Vec<_>>()
        .into_iter()
        .map(|(name, input)| {
            // KernelInput has no ordering; keep a precise textual mode for the set.
            (
                name,
                match input {
                    KernelInput::Fresh => "fresh",
                    KernelInput::Module => "module",
                    KernelInput::Export => "export",
                },
            )
        })
        .collect();
    ensure!(
        env.kernels.len() == 7
            && counted == BTreeSet::from([("lean-4.33.1", "fresh"), ("lean4lean-4.33.1", "fresh")]),
        "base profile does not contain the two qualified fresh counted kernels"
    );
    let advisory: BTreeSet<_> = env
        .kernels
        .iter()
        .filter(|k| !k.counts && k.input == KernelInput::Export)
        .map(|k| k.name.as_str())
        .collect();
    ensure!(
        advisory
            == BTreeSet::from([
                "lean-default-4.36",
                "lean-paranoid-4.36",
                "nanoda-4.36",
                "con-leche-4.36",
                "con-ron-4.36"
            ]),
        "base profile does not contain every qualified export reader"
    );
    Ok(image.clone())
}

fn check_completed(
    ctx: &Context<'_>,
    spec: &PairSpec,
    steps: &[StepRecord],
    image: &str,
) -> anyhow::Result<()> {
    ensure!(
        RunResult::of_steps(steps) == RunResult::Pass,
        "base verification did not pass"
    );
    for f in &spec.challenge {
        check_build(
            step(steps, &format!("{}{}", module::BUILD_STEP_PREFIX, f.module))?,
            image,
        )?;
    }
    for name in [
        "build:solution",
        "export:challenge",
        "export:solution",
        "check:modules",
    ] {
        isolated_ok(step(steps, name)?, image)?;
    }
    let check = step(steps, "check:modules")?;
    let module_tool = ctx
        .env
        .module_check
        .as_ref()
        .context("base module checker missing")?;
    let expected_check = [
        module_tool.display().to_string(),
        "--root".into(),
        "/work/root/QedRoot.olean".into(),
    ]
    .into_iter()
    .chain(spec.challenge.iter().map(|f| f.module.clone()))
    .chain(std::iter::once(SUBMISSION.into()))
    .collect::<Vec<_>>();
    ensure!(
        check.command == expected_check && check.counts,
        "base module check command differs"
    );
    for k in &ctx.env.kernels {
        let s = step(steps, &format!("kernel:{}", k.name))?;
        isolated_ok(s, image)?;
        let binary = k.argv.first().context("kernel binary missing")?;
        ensure!(
            s.counts == k.counts
                && s.kind == StepKind::Kernel
                && digest_output(s, "binary_sha256")? == tool_sha256(Path::new(binary)),
            "base kernel {} differs from the measured binary or counting policy",
            k.name
        );
        if k.counts {
            ensure!(
                k.argv == [binary.clone(), "--fresh".into(), "{root}".into()]
                    && s.command == [binary.clone(), "--fresh".into(), ROOT_MODULE.into()]
                    && s.outputs.get("input").and_then(Value::as_str) == Some("fresh"),
                "base counted kernel {} did not replay the full fresh root",
                k.name
            );
        } else {
            ensure!(
                s.outputs.get("input").and_then(Value::as_str) == Some("export"),
                "base advisory kernel did not read its export"
            );
        }
    }
    if ctx.env.comparator.is_some() {
        let cmp = step(steps, "compare:comparator")?;
        ensure!(
            matches!(cmp.verdict, StepVerdict::Ok | StepVerdict::NotApplicable),
            "base comparator did not complete"
        );
        if cmp.verdict == StepVerdict::Ok {
            isolated_ok(cmp, image)?;
        }
    }
    Ok(())
}

/// One measured view, using the same pinned toolchain/path as the counted checker.
/// stdout is transferred through the normal designated-file collector, not pod logs.
fn view_name(observer: Observer, target: &str) -> String {
    format!(
        "observe:dependency-view:{}:{target}",
        match observer {
            Observer::Lean => "lean",
            Observer::Lean4Lean => "lean4lean",
        }
    )
}

fn view_command(
    ctx: &Context<'_>,
    roots: &[Root],
    mode: Mode,
    target: &str,
    observer: Observer,
) -> anyhow::Result<(crate::local::Command, std::path::PathBuf, String)> {
    let (name, reader) = match observer {
        Observer::Lean => (
            "lean",
            ctx.env
                .exporter
                .parent()
                .context("view reader directory missing")?
                .join("qed-view-report"),
        ),
        Observer::Lean4Lean => {
            let k = ctx
                .env
                .kernels
                .iter()
                .find(|k| k.name == "lean4lean-4.33.1")
                .context("independent checker missing")?;
            let bin = k
                .argv
                .first()
                .context("independent checker binary missing")?;
            (
                "lean4lean",
                Path::new(bin)
                    .parent()
                    .context("independent view reader directory missing")?
                    .join("qed-lean4lean-view-report"),
            )
        }
    };
    let binary_sha256 = tool_sha256(&reader);
    ensure!(
        module::is_sha256(&binary_sha256),
        "pinned view reader is missing"
    );
    let flag = if mode == Mode::Fresh {
        "--fresh"
    } else {
        "--module"
    };
    let mut argv = vec![reader.display().to_string(), flag.into(), target.into()];
    let lp = roots
        .iter()
        .map(|r| r.path.display().to_string())
        .collect::<Vec<_>>()
        .join(":");
    for root in roots {
        argv.extend(["--root".into(), root.path.display().to_string()]);
    }
    let out = ctx
        .work
        .join(format!("exports/dependency-view-{name}-{target}.json"));
    let mut cmd = ctx.base_cmd(argv, Path::new("/tmp"));
    cmd.env = ctx.lean_env(&lp);
    cmd.ro.extend(roots.iter().map(|r| r.path.clone()));
    cmd.stdout_to = Some(out.clone());
    cmd.max_file_bytes = 16 << 20;

    Ok((cmd, out, binary_sha256))
}

pub(super) async fn observe_view_at(
    rec: &Recorder<'_>,
    ctx: &Context<'_>,
    idx: u32,
    roots: &[Root],
    mode: Mode,
    target: &str,
    observer: Observer,
) -> (StepRecord, anyhow::Result<MeasuredView>) {
    let name = view_name(observer, target);
    let (cmd, out, binary_sha256) = match view_command(ctx, roots, mode, target, observer) {
        Ok(prepared) => prepared,
        Err(err) => {
            let step = rec
                .unrun_at(
                    idx,
                    &name,
                    StepKind::Analyze,
                    true,
                    StepVerdict::Fault,
                    "measured import observer is unavailable",
                )
                .await;
            return (step, Err(err));
        }
    };
    let ran = rec
        .run(
            idx,
            &name,
            StepKind::Analyze,
            cmd,
            true,
            classify_export,
            BTreeMap::from([("binary_sha256".into(), json!(binary_sha256))]),
        )
        .await;
    let mut step = ran.record;
    let result = async {
        ensure!(
            ran.outcome.ok(),
            "measured import observer did not complete"
        );
        isolated_ok(&step, &ctx.executor.image())?;
        let roots = roots.to_vec();
        let target = target.to_string();
        let view = tokio::task::spawn_blocking(move || {
            import_observation::bind_with(
                import_observation::read(&out)?,
                &roots,
                mode,
                &target,
                observer,
            )
        })
        .await??;
        let sha = canonical::sha256_of_serializable(&view)?;
        step.outputs.insert("bound_view_sha256".into(), json!(sha));
        Ok(MeasuredView {
            step: idx,
            observer,
            binary_sha256,
            view,
        })
    }
    .await;
    if let Err(err) = &result {
        step.verdict = StepVerdict::Fault;
        step.reason = format!("could not establish exact measured import view: {err:#}");
    }
    rec.announce(&step).await;
    (step, result)
}

pub(super) async fn observe_view(
    rec: &mut Recorder<'_>,
    ctx: &Context<'_>,
    roots: &[Root],
    mode: Mode,
    target: &str,
    observer: Observer,
) -> anyhow::Result<MeasuredView> {
    let (step, result) =
        observe_view_at(rec, ctx, rec.next_idx(), roots, mode, target, observer).await;
    rec.record(step);
    result
}

fn base_parts(
    spec: &PairSpec,
    steps: &[StepRecord],
    fresh: &BoundObservation,
) -> anyhow::Result<(Vec<BasePart>, Vec<ObservedModuleDeclarations>)> {
    let selected: BTreeSet<_> = spec.challenge.iter().map(|f| f.module.as_str()).collect();
    let observed: BTreeSet<_> = fresh
        .observation
        .modules
        .iter()
        .filter(|m| {
            fresh
                .parts
                .iter()
                .any(|p| p.role == RootRole::Dependency && p.region == m.oleans[0])
        })
        .map(|m| m.module.as_str())
        .collect();
    ensure!(
        selected.len() == spec.challenge.len() && selected == observed,
        "fresh root does not cover exactly the selected base modules"
    );
    let mut parts = Vec::new();
    let mut decls = Vec::new();
    for f in &spec.challenge {
        let m = fresh
            .observation
            .modules
            .iter()
            .find(|m| m.module == f.module)
            .context("selected base module missing")?;
        let part = fresh
            .parts
            .iter()
            .find(|p| p.region == m.oleans[0] && p.role == RootRole::Dependency)
            .context("base part missing from bound view")?;
        let build = step(steps, &format!("{}{}", module::BUILD_STEP_PREFIX, f.module))?;
        ensure!(
            part.sha256 == digest_output(build, "olean_sha256")?
                && part.region.path == module_path(&f.module)?.replace(".lean", ".olean"),
            "base part differs from the fresh sealed build"
        );
        parts.push(BasePart {
            module: f.module.clone(),
            path: part.region.path.clone(),
            source_sha256: qed_core::sha256_hex(f.text.as_bytes()),
            module_key: digest_output(build, module::MODULE_KEY)?,
            bytes: part.region.bytes,
            sha256: part.sha256.clone(),
        });
        decls.push(ObservedModuleDeclarations {
            module: f.module.clone(),
            names: m
                .run_declared_names
                .clone()
                .context("base declaration inventory missing")?,
        });
    }
    Ok((parts, decls))
}

/// Capture selected actual ordinary pair once, after every configured checker finished.
pub(super) async fn capture_base(
    rec: &mut Recorder<'_>,
    ctx: &Context<'_>,
    spec: &PairSpec,
    solution_path: &str,
    challenge_export: &Path,
) {
    let result = async {
        let image = profile(ctx, spec)?;
        check_completed(ctx, spec, &rec.steps, &image)?;
        let root_dir = ctx.work.join("root");
        let tc = ctx.env.toolchain_dir.join("lib/lean");
        let expected_roots = [
            Root {
                path: tc,
                role: RootRole::Toolchain,
            },
            Root {
                path: ctx.work.join("sealed/solution"),
                role: RootRole::Solution,
            },
            Root {
                path: ctx.work.join("sealed/challenge"),
                role: RootRole::Dependency,
            },
            Root {
                path: root_dir.clone(),
                role: RootRole::Synthetic,
            },
        ];
        let actual = format!("{solution_path}:{}", root_dir.display());
        ensure!(
            expected_roots
                .iter()
                .map(|r| r.path.display().to_string())
                .collect::<Vec<_>>()
                .join(":")
                == actual,
            "base observation search order differs from counted fresh kernels"
        );
        let fresh = observe_view(
            rec,
            ctx,
            &expected_roots,
            Mode::Fresh,
            ROOT_MODULE,
            Observer::Lean,
        )
        .await?;
        let l4_fresh = observe_view(
            rec,
            ctx,
            &expected_roots,
            Mode::Fresh,
            ROOT_MODULE,
            Observer::Lean4Lean,
        )
        .await?;
        // Only the same actual Lean fresh finalizer can establish equal observations.
        let mut normalized = l4_fresh.view.clone();
        normalized.observation.schema = import_observation::SCHEMA.into();
        normalized.observation.lean4lean_commit = None;
        normalized.observation.finalized_main_module = None;
        ensure!(
            normalized == fresh.view,
            "the actual two full-fresh import observations differ"
        );
        let (parts, observed) = base_parts(spec, &rec.steps, &fresh.view)?;
        let solution = fresh
            .view
            .parts
            .iter()
            .find(|p| {
                p.role == RootRole::Solution && p.region.path == format!("{SUBMISSION}.olean")
            })
            .context("base fresh view omitted its solution")?;
        ensure!(
            solution.sha256 == digest_output(step(&rec.steps, "build:solution")?, "olean_sha256")?,
            "base solution view differs from the sealed build"
        );
        let root = fresh
            .view
            .parts
            .iter()
            .find(|p| p.role == RootRole::Synthetic && p.region.path == "QedRoot.olean")
            .context("synthetic root is missing")?;
        ensure!(
            root.sha256 == file_sha256(&root_dir.join("QedRoot.olean"))?,
            "fresh root changed"
        );
        let mut modules = Vec::new();
        for (p, names) in parts.iter().zip(&observed) {
            for observer in [Observer::Lean, Observer::Lean4Lean] {
                let view =
                    observe_view(rec, ctx, &expected_roots, Mode::Module, &p.module, observer)
                        .await?;
                let target = view
                    .view
                    .parts
                    .last()
                    .context("standalone base target missing")?;
                ensure!(
                    target.role == RootRole::Dependency
                        && target.sha256 == p.sha256
                        && target.region.path == p.path
                        && view.view.observation.target_run_declared_names.as_ref()
                            == Some(&names.names),
                    "standalone base target differs from the full fresh view"
                );
                modules.push(view);
            }
        }
        let turn = export_reads().await;
        let limits = Limits {
            max_bytes: ctx.limits.max_bytes.min(64 << 20),
            max_line_bytes: ctx.limits.max_line_bytes,
        };
        let export = read_export(challenge_export, limits, &turn).map_err(anyhow::Error::msg)?;
        let expected_modules = parts.iter().map(|p| p.module.clone()).collect::<Vec<_>>();
        let axioms = checked_base_declarations(&export, &expected_modules, &observed)
            .map_err(anyhow::Error::msg)?;
        ensure!(
            axioms.export_sha256
                == digest_output(step(&rec.steps, "analyze")?, "challenge_export_sha256")?,
            "base axiom report differs from QED's analyzed challenge export"
        );
        drop(turn);
        let bundle = BaseBundle {
            schema: BUNDLE_SCHEMA.into(),
            pair_input_sha256: spec.replay_input_sha256()?,
            environment_sha256: canonical::sha256_of_serializable(ctx.env)?,
            reference_sha256: ctx.reference_sha256.clone(),
            parts,
        };
        let bundle_sha256 = canonical::sha256_of_serializable(&bundle)?;
        let report = BaseReport {
            schema: REPORT_SCHEMA.into(),
            bundle,
            run_id: ctx.run_id.clone(),
            image,
            fresh: vec![fresh, l4_fresh],
            modules,
            axioms,
            preceding_step_sha256: rec
                .steps
                .iter()
                .map(canonical::sha256_of_serializable)
                .collect::<Result<Vec<_>, _>>()?,
        };
        let bytes = canonical::to_vec_of(&report)?;
        ensure!(
            bytes.len() <= MAX_REPORT_BYTES,
            "base coverage report exceeds its size bound"
        );
        let report_bytes = bytes.len();
        let check_report_sha256 = qed_core::sha256_hex(&bytes);
        ensure!(
            ctx.blobs.put(bytes).await? == check_report_sha256,
            "base report blob digest differs"
        );
        Ok::<_, anyhow::Error>(BTreeMap::from([
            ("bundle_sha256".into(), json!(bundle_sha256)),
            ("check_report_sha256".into(), json!(check_report_sha256)),
            ("check_report_bytes".into(), json!(report_bytes)),
            ("parts".into(), json!(report.bundle.parts)),
        ]))
    }
    .await;
    rec.trusted(
        BASE_CAPTURE_STEP,
        StepKind::Analyze,
        vec!["qed-verify".into(), "capture-dependency-base".into()],
        |_| match result {
            Ok(outputs) => (StepVerdict::Ok, String::new(), outputs),
            Err(err) => (
                StepVerdict::Fault,
                format!("base dependency evidence was not established: {err:#}"),
                BTreeMap::new(),
            ),
        },
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use qed_core::run::{StepKind, StepVerdict};

    #[test]
    fn only_a_fresh_isolated_matching_build_can_be_captured() {
        let image = "verify@sha256:test";
        let mut step = StepRecord {
            idx: 1,
            name: "build:challenge:Base".into(),
            kind: StepKind::Build,
            command: vec!["lean".into()],
            image: image.into(),
            sandbox: "job:gvisor-qed".into(),
            started_at: "".into(),
            finished_at: "".into(),
            wall_ms: 1,
            cpu_ms: 1,
            peak_memory_bytes: 1,
            exit_code: Some(0),
            signal: None,
            verdict: StepVerdict::Ok,
            counts: true,
            reason: "".into(),
            log: None,
            outputs: BTreeMap::from([
                ("olean_sha256".into(), json!("a".repeat(64))),
                (module::MODULE_KEY.into(), json!("b".repeat(64))),
            ]),
        };
        assert!(check_build(&step, image).is_ok());
        step.outputs
            .insert(module::REUSED_FROM.into(), json!("previous"));
        assert!(check_build(&step, image).is_err());
        step.outputs.remove(module::REUSED_FROM);
        step.outputs
            .insert(module::UNSEALED_PARTS.into(), json!(["out.olean.private"]));
        assert!(check_build(&step, image).is_err());
        step.outputs.remove(module::UNSEALED_PARTS);
        step.sandbox = "trusted".into();
        assert!(check_build(&step, image).is_err());
    }
}
