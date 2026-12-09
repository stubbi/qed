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

pub const BASE_CAPTURE_STEP: &str = qed_core::attestation::DEPENDENCY_BASE_CAPTURE_STEP;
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
        validate_core_env(env)?;
        ensure!(
            self.schema == REPORT_SCHEMA
                && self.bundle.schema == BUNDLE_SCHEMA
                && self.bundle.parts.len() == 2
                && module::is_sha256(&self.bundle.pair_input_sha256)
                && self.bundle.environment_sha256 == canonical::sha256_of_serializable(env)?
                && self.bundle.reference_sha256 == reference_sha256
                && self.bundle.reference_sha256 == a.evidence.reference_sha256
                && a.environment.id == env.id
                && a.environment.toolchain == env.toolchain
                && a.environment.lean_githash == import_observation::LEAN_PIN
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
                && capture.command == ["qed-verify", "capture-dependency-base"]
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
                && a.steps.get(capture.idx as usize) == Some(capture)
                && a.steps.len() == prior.len() + 2
                && a.steps.last().is_some_and(|s| s.name == "seal"
                    && s.kind == StepKind::Seal
                    && s.verdict == StepVerdict::Ok
                    && s.counts
                    && s.sandbox == "trusted"),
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
        let names = self
            .bundle
            .parts
            .iter()
            .map(|p| p.module.clone())
            .collect::<Vec<_>>();
        let qed_core::attestation::Subject::Pair(subject) = &a.subject else {
            anyhow::bail!("base verification is not an ordinary pair")
        };
        ensure!(
            subject.source == "verification-requests"
                && subject
                    .inputs
                    .iter()
                    .filter(|i| i.role == "challenge")
                    .map(|i| i.module.as_str())
                    .eq(names.iter().map(String::as_str))
                && subject
                    .inputs
                    .iter()
                    .filter(|i| i.role == "solution" && i.module == SUBMISSION)
                    .count()
                    == 1,
            "base signed subject differs from captured ordinary pair"
        );
        check_completed(env, &names, prior, &self.image)?;
        for expected in
            std::iter::once(("lean", env.lean())).chain(env.kernels.iter().filter_map(|k| {
                k.argv
                    .first()
                    .map(|p| (k.name.as_str(), std::path::PathBuf::from(p)))
            }))
        {
            let (name, path) = expected;
            ensure!(
                a.environment
                    .tools
                    .iter()
                    .filter(|t| t.name == name && t.sha256 == tool_sha256(&path))
                    .count()
                    == 1,
                "base signed tool identity differs from the current exact image"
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
        let fresh = self.fresh_for(Observer::Lean)?;
        let raw_roots = &fresh.observation.roots;
        ensure!(
            raw_roots.len() == 4 && raw_roots[0] == env.toolchain_dir.join("lib/lean"),
            "base historical roots differ from the core image"
        );
        let work = raw_roots[3]
            .parent()
            .context("base historical work root missing")?;
        ensure!(
            work.file_name().and_then(|n| n.to_str()) == Some(&format!("qed-run-{}", self.run_id))
                && raw_roots[1] == work.join("sealed/solution")
                && raw_roots[2] == work.join("sealed/challenge")
                && raw_roots[3] == work.join("root"),
            "base historical roots differ from the exact run"
        );
        let mut observed_steps = BTreeSet::new();
        for (view, mode) in self
            .fresh
            .iter()
            .map(|v| (v, Mode::Fresh))
            .chain(self.modules.iter().map(|v| (v, Mode::Module)))
        {
            let s = prior
                .get(view.step as usize)
                .context("base observation step missing")?;
            let observation = &view.view.observation;
            let target = observation.target.as_str();
            let (label, reader) = reader_path(env, view.observer)?;
            let flag = if mode == Mode::Fresh {
                "--fresh"
            } else {
                "--module"
            };
            let mut expected = vec![reader.display().to_string(), flag.into(), target.into()];
            for path in raw_roots {
                expected.extend([
                    "--root".into(),
                    path.display()
                        .to_string()
                        .replace(&work.display().to_string(), "/work"),
                ]);
            }
            expected.push(format!(
                "> /work/exports/dependency-view-{label}-{target}.json"
            ));
            let schema = if view.observer == Observer::Lean {
                import_observation::SCHEMA
            } else {
                import_observation::LEAN4LEAN_SCHEMA
            };
            ensure!(
                observed_steps.insert(view.step)
                    && s.idx == view.step
                    && s.name == view_name(view.observer, target)
                    && s.command == expected
                    && s.kind == StepKind::Analyze
                    && s.counts
                    && observation.mode == mode
                    && observation.schema == schema
                    && observation.roots == *raw_roots
                    && observation.lean_githash == import_observation::LEAN_PIN
                    && observation.ordinary_names_disjoint
                    && observation.ordinary_selected_constants_match
                    && (if mode == Mode::Fresh {
                        target == ROOT_MODULE
                    } else {
                        names.iter().any(|n| n == target)
                    })
                    && digest_output(s, "binary_sha256")? == view.binary_sha256
                    && view.binary_sha256 == tool_sha256(&reader)
                    && digest_output(s, "bound_view_sha256")?
                        == canonical::sha256_of_serializable(&view.view)?,
                "base observation was not bound by its actual exact step"
            );
            isolated_ok(s, &self.image)?;
        }
        // The historical signed capture must bind the same bytes that the v1 transport names.
        // Rechecking only declaration names would allow an inconsistent report about an unused part.
        let dependency_parts: Vec<_> = fresh
            .parts
            .iter()
            .filter(|p| p.role == RootRole::Dependency)
            .collect();
        ensure!(
            dependency_parts.len() == self.bundle.parts.len(),
            "base signed view has a different dependency part set"
        );
        let solution_parts: Vec<_> = fresh
            .parts
            .iter()
            .filter(|p| p.role == RootRole::Solution)
            .collect();
        ensure!(
            solution_parts.len() == 1
                && solution_parts[0].region.path == "QedSubmission.olean"
                && solution_parts[0].region.part == "olean"
                && solution_parts[0].region.root_index == 1
                && solution_parts[0].sha256
                    == digest_output(step(prior, "build:solution")?, "olean_sha256")?,
            "base signed solution view differs from its sealed build"
        );
        let mut declared = BTreeSet::new();
        for (part, module) in self.bundle.parts.iter().zip(&self.axioms.modules) {
            let measured = fresh
                .observation
                .modules
                .iter()
                .find(|m| m.module == part.module)
                .context("base module observation missing")?;
            let mut observed_parts = dependency_parts
                .iter()
                .filter(|p| p.region.path == part.path);
            let observed_part = observed_parts
                .next()
                .context("base signed dependency part missing")?;
            ensure!(
                observed_parts.next().is_none()
                    && observed_part.region.root_index == 2
                    && observed_part.region.part == "olean"
                    && observed_part.region.bytes == part.bytes
                    && observed_part.sha256 == part.sha256
                    && measured.oleans.as_slice() == [observed_part.region.clone()]
                    && measured.ir_parts.is_empty(),
                "base signed dependency view differs from its sealed part"
            );
            let names = measured
                .run_declared_names
                .as_ref()
                .context("base declaration inventory missing")?;
            ensure!(
                !names.is_empty()
                    && names
                        .iter()
                        .map(String::as_str)
                        .eq(module.declarations.iter().map(|d| d.name.as_str())),
                "base declaration evidence does not cover the observed inventory"
            );
            for d in &module.declarations {
                ensure!(
                    !d.name.is_empty()
                        && declared.insert(&d.name)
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
                        .iter()
                        .all(|h| module::is_sha256(h))
                        && d.value_sha256.as_deref().is_none_or(module::is_sha256)
                        && (!matches!(d.kind.as_str(), "def" | "theorem" | "opaque")
                            || d.value_sha256.is_some())
                        && d.axioms
                            .iter()
                            .all(|a| crate::export::STANDARD_AXIOMS.contains(&a.as_str()))
                        && d.axioms.windows(2).all(|w| w[0] < w[1]),
                    "base declaration evidence is incomplete or conditional"
                );
            }
        }
        check_fresh_root(fresh, &names, prior)?;
        let mut normalized = self.fresh_for(Observer::Lean4Lean)?.clone();
        normalized.observation.schema = import_observation::SCHEMA.into();
        normalized.observation.lean4lean_commit = None;
        normalized.observation.finalized_main_module = None;
        ensure!(
            normalized == *fresh,
            "base actual full-fresh observations differ"
        );
        for observer in [Observer::Lean, Observer::Lean4Lean] {
            let full = self.fresh_for(observer)?;
            check_fresh_root(full, &names, prior)?;
            for part in &self.bundle.parts {
                let mut matching = self
                    .modules
                    .iter()
                    .filter(|v| v.observer == observer && v.view.observation.target == part.module);
                let view = matching
                    .next()
                    .context("base standalone observation missing")?;
                ensure!(
                    matching.next().is_none(),
                    "base standalone observation repeated"
                );
                crate::import_coverage::check_covered_imports(full, &view.view, None, observer)
                    .map_err(anyhow::Error::msg)?;
            }
        }
        Ok(())
    }
}

pub(super) fn step<'a>(steps: &'a [StepRecord], name: &str) -> anyhow::Result<&'a StepRecord> {
    let mut matches = steps.iter().filter(|s| s.name == name);
    let found = matches
        .next()
        .with_context(|| format!("required step {name} is missing"))?;
    ensure!(matches.next().is_none(), "required step {name} is repeated");
    Ok(found)
}

pub(super) fn digest_output(s: &StepRecord, key: &str) -> anyhow::Result<String> {
    let value = s
        .outputs
        .get(key)
        .and_then(Value::as_str)
        .filter(|v| module::is_sha256(v))
        .with_context(|| format!("{} did not record {key}", s.name))?;
    Ok(value.to_string())
}

pub(super) fn isolated_ok(s: &StepRecord, image: &str) -> anyhow::Result<()> {
    ensure!(
        s.image == image
            && s.sandbox == SANDBOX
            && s.exit_code == Some(0)
            && s.signal.is_none()
            && s.verdict == StepVerdict::Ok,
        "required isolated step {} did not succeed in the exact image",
        s.name
    );
    // The selected executor must bind the actual admitted Job, owned terminal Pod and
    // runtime immutable image for every dispatched attempt. Intended command metadata alone
    // does not establish this evidence.
    let timing: crate::telemetry::KubernetesStepTiming = serde_json::from_value(
        s.outputs
            .get("kubernetes_timing")
            .cloned()
            .context("required actual Kubernetes timing is missing")?,
    )?;
    let attempts: Vec<_> = timing
        .attempts
        .iter()
        .filter(|a| a.job_elapsed_ms.is_some())
        .collect();
    let last = attempts
        .last()
        .context("required isolated step has no actual dispatched Job")?;
    ensure!(
        last.job_exit_code == s.exit_code
            && last.job_signal == s.signal
            && last.job_timed_out == Some(false)
            && attempts.iter().all(|a| a
                .pod_timing
                .as_ref()
                .and_then(|p| p.strict_dependency_readback.as_ref())
                .is_some_and(|r| r.matches(image, a.job_exit_code, a.job_signal))),
        "required isolated step {} has no matching actual strict Job/Pod evidence",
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
    validate_core_env(env)?;
    Ok(image.clone())
}

pub(super) fn validate_core_env(env: &crate::env::Environment) -> anyhow::Result<()> {
    ensure!(
        env.id == "v4.33.1-core"
            && env.toolchain == "leanprover/lean4:v4.33.1"
            && env.kernel_profile == "v4.33-fresh+v4.36-advisory"
            && env.packages.is_empty()
            && env.lean_path.is_empty(),
        "base is outside the pinned ordinary core descriptor"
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
    Ok(())
}

fn check_completed(
    env: &crate::env::Environment,
    modules: &[String],
    steps: &[StepRecord],
    image: &str,
) -> anyhow::Result<()> {
    ensure!(
        RunResult::of_steps(steps) == RunResult::Pass,
        "base verification did not pass"
    );
    for name in modules {
        check_build(
            step(steps, &format!("{}{}", module::BUILD_STEP_PREFIX, name))?,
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
    let module_tool = env
        .module_check
        .as_ref()
        .context("base module checker missing")?;
    let expected_check = [
        module_tool.display().to_string(),
        "--root".into(),
        "/work/root/QedRoot.olean".into(),
    ]
    .into_iter()
    .chain(modules.iter().cloned())
    .chain(std::iter::once(SUBMISSION.into()))
    .collect::<Vec<_>>();
    ensure!(
        check.command == expected_check && check.counts,
        "base module check command differs"
    );
    for k in &env.kernels {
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
            check_advisory(env, k, steps, s)?;
        }
    }
    if env.comparator.is_some() {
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

pub(super) fn check_advisory(
    env: &crate::env::Environment,
    k: &crate::env::KernelSpec,
    steps: &[StepRecord],
    s: &StepRecord,
) -> anyhow::Result<()> {
    let expected = k
        .argv
        .iter()
        .map(|arg| {
            arg.replace("{export}", "/work/exports/solution.ndjson")
                .replace("{config}", &format!("/work/scratch/{}.json", k.name))
        })
        .collect::<Vec<_>>();
    let solution_sha = digest_output(step(steps, "analyze")?, "solution_export_sha256")?;
    ensure!(
        env.kernels.iter().any(|spec| spec == k)
            && k.input == KernelInput::Export
            && s.outputs.get("input").and_then(Value::as_str) == Some("export")
            && digest_output(s, "export_sha256")? == solution_sha
            && s.command == expected
            && ![
                "checked_export_sha256",
                "left_out_unsafe",
                "left_out_partial",
                "left_out"
            ]
            .iter()
            .any(|key| s.outputs.contains_key(*key)),
        "the selected ordinary advisory reader did not replay the complete exact export"
    );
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

pub(super) fn reader_path(
    env: &crate::env::Environment,
    observer: Observer,
) -> anyhow::Result<(&'static str, std::path::PathBuf)> {
    Ok(match observer {
        Observer::Lean => (
            "lean",
            env.exporter
                .parent()
                .context("view reader directory missing")?
                .join("qed-view-report"),
        ),
        Observer::Lean4Lean => {
            let k = env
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
    })
}

fn view_command(
    ctx: &Context<'_>,
    roots: &[Root],
    mode: Mode,
    target: &str,
    observer: Observer,
) -> anyhow::Result<(crate::local::Command, std::path::PathBuf, String)> {
    let (name, reader) = reader_path(ctx.env, observer)?;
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

fn check_fresh_root(
    view: &BoundObservation,
    modules: &[String],
    steps: &[StepRecord],
) -> anyhow::Result<()> {
    let names = modules
        .iter()
        .cloned()
        .chain(std::iter::once(SUBMISSION.into()))
        .collect::<Vec<_>>();
    check_fresh_targets(view, &names, steps)
}

pub(super) fn check_fresh_targets(
    view: &BoundObservation,
    names: &[String],
    steps: &[StepRecord],
) -> anyhow::Result<()> {
    let root = view
        .observation
        .modules
        .iter()
        .find(|m| m.module == ROOT_MODULE)
        .context("full fresh synthetic root missing")?;
    let imports = names
        .iter()
        .map(|module| import_observation::Import {
            module: module.clone(),
            import_all: false,
            is_exported: true,
            is_meta: false,
        })
        .collect::<Vec<_>>();
    let part = view
        .parts
        .iter()
        .find(|p| p.role == RootRole::Synthetic && p.region.path == "QedRoot.olean")
        .context("full fresh root file missing")?;
    let check = step(steps, "check:modules")?;
    ensure!(
        root.declared_imports == imports
            && root.run_declared_names.as_deref() == Some(&[])
            && part.sha256 == digest_output(check, "root_olean_sha256")?
            && check
                .outputs
                .get("root_olean_bytes")
                .and_then(Value::as_u64)
                == Some(part.region.bytes)
            && check.outputs.get("root_imports") == Some(&json!(names)),
        "actual full fresh root does not bind the checked module list and pre-dispatch digest"
    );
    Ok(())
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
        check_completed(
            ctx.env,
            &spec
                .challenge
                .iter()
                .map(|f| f.module.clone())
                .collect::<Vec<_>>(),
            &rec.steps,
            &image,
        )?;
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
        check_fresh_root(
            &fresh.view,
            &spec
                .challenge
                .iter()
                .map(|f| f.module.clone())
                .collect::<Vec<_>>(),
            &rec.steps,
        )?;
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
            root.sha256 == file_sha256(&root_dir.join("QedRoot.olean"))?
                && root.sha256
                    == digest_output(step(&rec.steps, "check:modules")?, "root_olean_sha256")?,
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
                let full = if observer == Observer::Lean {
                    &fresh.view
                } else {
                    &l4_fresh.view
                };
                crate::import_coverage::check_covered_imports(full, &view.view, None, observer)
                    .map_err(anyhow::Error::msg)?;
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
        let image = format!("ghcr.io/stubbi/qed-verify@sha256:{}", "a".repeat(64));
        let mut step = StepRecord {
            idx: 1,
            name: "build:challenge:Base".into(),
            kind: StepKind::Build,
            command: vec!["lean".into()],
            image: image.clone(),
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
        // The positive policy fixture simulates an exact, successful owned Job readback.
        // No real Kubernetes or mathematical coverage is inferred by this unit test.
        assert!(check_build(&step, &image).is_err());
        let readback = crate::telemetry::StrictDependencyReadback {
            schema: crate::telemetry::StrictDependencyReadback::SCHEMA.into(),
            submitted_job_spec_sha256: "1".repeat(64),
            admitted_job_spec_sha256: "2".repeat(64),
            final_job_spec_sha256: "2".repeat(64),
            pod_spec_sha256: "3".repeat(64),
            pod_labels_sha256: "4".repeat(64),
            job_uid_sha256: "5".repeat(64),
            pod_uid_sha256: "6".repeat(64),
            terminal_status_sha256: "7".repeat(64),
            image: image.clone(),
            image_id: image.clone(),
            exit_code: Some(0),
            signal: None,
        };
        step.outputs.insert(
            "kubernetes_timing".into(),
            json!(crate::telemetry::KubernetesStepTiming {
                attempts: vec![crate::telemetry::KubernetesAttemptTiming {
                    job_elapsed_ms: Some(1),
                    job_exit_code: Some(0),
                    job_timed_out: Some(false),
                    pod_timing: Some(crate::telemetry::KubernetesPodTiming {
                        strict_dependency_readback: Some(readback),
                        ..Default::default()
                    }),
                    ..Default::default()
                }],
                ..Default::default()
            }),
        );
        assert!(check_build(&step, &image).is_ok());
        step.outputs
            .insert(module::REUSED_FROM.into(), json!("previous"));
        assert!(check_build(&step, &image).is_err());
        step.outputs.remove(module::REUSED_FROM);
        step.outputs
            .insert(module::UNSEALED_PARTS.into(), json!(["out.olean.private"]));
        assert!(check_build(&step, &image).is_err());
        step.outputs.remove(module::UNSEALED_PARTS);
        step.sandbox = "trusted".into();
        assert!(check_build(&step, &image).is_err());
    }
}
