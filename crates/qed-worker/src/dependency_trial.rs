//! Admit one exact owner-bound private dependency report before dispatch. No public package,
//! global environment row, client entitlement, or verifier policy is changed.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use async_trait::async_trait;
use futures::StreamExt;
use qed_core::{
    blob,
    db::{
        dependency_base_capture::TrialMode,
        dependency_evidence::{self, AuthorizedLogEvidence, EvidenceRequest, EvidenceScope},
    },
    run::RunResult,
};
use qed_verify::{
    env::{Environment, ROOT_MODULE},
    local::{Command, Outcome},
    pipeline::{self, BaseReport, DependencyTrial, DependencyTrialMode, Executor},
    spec::{SUBMISSION, Spec},
};
use uuid::Uuid;

use crate::{
    app::App,
    dependency_base_capture::SelectedTrial,
    private_dependencies::{self, ExpectedPart, MaterializedDependencies},
};

pub struct AdmittedTrial<'a> {
    selected: SelectedTrial<'a>,
    pub environment: Environment,
    pub materialized: MaterializedDependencies,
    base: BaseReport,
    base_verification: String,
    inclusion: AuthorizedLogEvidence,
}

impl AdmittedTrial<'_> {
    pub fn owner(&self) -> Uuid {
        self.selected.owner
    }

    pub fn policy(&self) -> DependencyTrial<'_> {
        DependencyTrial {
            mode: mode(self.selected.config.mode()),
            base: &self.base,
            dependency_root: self.materialized.root(),
            base_verification: &self.base_verification,
            bundle_sha256: self.selected.config.bundle_sha256(),
            base_check_report_sha256: self.selected.config.check_report_sha256(),
            inclusion: self.inclusion.inclusion(),
        }
    }

    /// The expected evidence comes from the selected run and the trusted pipeline's independent
    /// report field, not from the marker on the attestation. A pass must also have the successful
    /// exact report step. The database writer independently checks scope under the job fence.
    pub fn check_record(&self, out: &pipeline::RunOutput) -> anyhow::Result<()> {
        let marker = out
            .dependency_record
            .as_ref()
            .context("selected dependency trial has no report")?;
        let policy = self.policy();
        let mut steps = out
            .attestation
            .steps
            .iter()
            .filter(|s| s.name == pipeline::TRIAL_REPORT_STEP);
        let step = steps
            .next()
            .context("selected dependency trial report step missing")?;
        ensure!(
            steps.next().is_none()
                && marker.valid()
                && marker.bundle_sha256 == policy.bundle_sha256
                && step.sandbox == "trusted"
                && step.kind == qed_core::run::StepKind::Analyze
                && step.counts
                && step
                    .outputs
                    .get("bundle_sha256")
                    .and_then(serde_json::Value::as_str)
                    == Some(policy.bundle_sha256)
                && step
                    .outputs
                    .get("base_check_report_sha256")
                    .and_then(serde_json::Value::as_str)
                    == Some(policy.base_check_report_sha256)
                && step
                    .outputs
                    .get("base_verification")
                    .and_then(serde_json::Value::as_str)
                    == Some(policy.base_verification)
                && step.outputs.get("mode") == Some(&serde_json::json!(policy.mode))
                && step
                    .outputs
                    .get("check_report_sha256")
                    .and_then(serde_json::Value::as_str)
                    == Some(&marker.check_report_sha256)
                && step
                    .outputs
                    .get("check_report_bytes")
                    .and_then(serde_json::Value::as_u64)
                    .is_some_and(|n| n > 0 && n <= pipeline::MAX_REPORT_BYTES as u64),
            "selected dependency trial has a different report identity"
        );
        if out.attestation.claim.result == RunResult::Pass {
            ensure!(
                step.verdict == qed_core::run::StepVerdict::Ok
                    && step.exit_code == Some(0)
                    && step
                        .outputs
                        .get("completed")
                        .and_then(serde_json::Value::as_bool)
                        == Some(true),
                "selected dependency trial has no completed check report"
            );
        }
        Ok(())
    }
}

fn mode(mode: TrialMode) -> DependencyTrialMode {
    match mode {
        TrialMode::Full => DependencyTrialMode::Full,
        TrialMode::Incremental => DependencyTrialMode::Incremental,
    }
}

/// A bounded, exact, independently signed read, followed by run-local RO byte materialization.
/// Any refusal precedes proof dispatch. The worker may then run the ordinary policy.
pub async fn admit<'a>(
    app: &App,
    selected: SelectedTrial<'a>,
    env: &Environment,
    reference_sha256: &str,
    spec: &Spec,
    run_id: Uuid,
) -> anyhow::Result<AdmittedTrial<'a>> {
    tokio::time::timeout(
        Duration::from_secs(60),
        admit_once(app, selected, env, reference_sha256, spec, run_id),
    )
    .await
    .map_err(|_| anyhow::anyhow!("private dependency admission timed out"))?
}

async fn admit_once<'a>(
    app: &App,
    selected: SelectedTrial<'a>,
    env: &Environment,
    reference_sha256: &str,
    spec: &Spec,
    run_id: Uuid,
) -> anyhow::Result<AdmittedTrial<'a>> {
    let pin = selected.config;
    let Spec::Pair(pair) = spec else {
        anyhow::bail!("selected dependency trial requires an ordinary pair")
    };
    ensure!(
        app.kube.is_some() && pair.challenge.len() == 1,
        "selected dependency trial requires one fresh Kubernetes pair challenge"
    );
    let evidence = dependency_evidence::authorized_log_evidence(
        &app.pool,
        Some(selected.owner),
        &EvidenceRequest {
            module_key: pin.base_module_key(),
            verification_id: pin.base_verification(),
            attestation_sha256: pin.base_attestation_sha256(),
        },
        pin.log_key(),
    )
    .await?
    .context("exact private base signed evidence is unavailable")?;
    ensure!(
        evidence.scope() == EvidenceScope::Private(selected.owner),
        "selected private base belongs to another scope"
    );
    let a = evidence.attestation();
    let mut reports = a
        .steps
        .iter()
        .filter(|step| step.name == pipeline::BASE_CAPTURE_STEP);
    let report = reports
        .next()
        .context("signed base has no capture report")?;
    ensure!(
        reports.next().is_none()
            && report
                .outputs
                .get("check_report_sha256")
                .and_then(serde_json::Value::as_str)
                == Some(pin.check_report_sha256()),
        "signed base does not name the selected capture report"
    );
    let bytes = report
        .outputs
        .get("check_report_bytes")
        .and_then(serde_json::Value::as_u64)
        .filter(|n| *n > 0 && *n <= pipeline::MAX_REPORT_BYTES as u64)
        .context("signed base report exceeds its bound")?;
    let mut stream = blob::checked(
        app.blobs.stream(pin.check_report_sha256()).await?,
        pin.check_report_sha256().into(),
        bytes,
    );
    let mut captured = Vec::with_capacity(bytes as usize);
    while let Some(chunk) = stream.next().await {
        captured.extend(chunk?);
    }
    let base = BaseReport::parse(&captured)?;
    base.validate_against(
        a,
        env,
        reference_sha256,
        pin.bundle_sha256(),
        pin.check_report_sha256(),
    )?;
    ensure!(
        base.bundle
            .parts
            .iter()
            .any(|p| p.module_key == pin.base_module_key()),
        "signed locator is not part of the selected bundle"
    );

    let mut reserved = env.module_roots(&[])?;
    reserved.extend([SUBMISSION.into(), ROOT_MODULE.into()]);
    for challenge in &pair.challenge {
        qed_verify::spec::check_challenge_module(&challenge.module, &reserved)?;
        reserved.insert(
            challenge
                .module
                .split('.')
                .next()
                .context("fresh challenge root missing")?
                .to_string(),
        );
    }
    let expected: Vec<_> = base
        .bundle
        .parts
        .iter()
        .map(|part| ExpectedPart {
            verification_id: pin.base_verification(),
            attestation_sha256: pin.base_attestation_sha256().into(),
            module_key: part.module_key.clone(),
            module: part.module.clone(),
            compiled_sha256: part.sha256.clone(),
            compiled_bytes: part.bytes,
        })
        .collect();
    let materialized = private_dependencies::materialize(
        &app.pool,
        app.blobs.as_ref(),
        selected.owner,
        run_id,
        pin.log_key(),
        &app.config.work_root,
        &expected,
        &reserved,
    )
    .await?;
    ensure!(
        materialized.owner() == selected.owner
            && materialized.run_id() == run_id
            && materialized.parts().len() == expected.len()
            && materialized
                .parts()
                .iter()
                .all(|p| p.evidence().attestation().attestation_sha256
                    == pin.base_attestation_sha256()),
        "private dependency byte transport differs from the admitted signed base"
    );
    let mut environment = env.clone();
    // This descriptor is scoped to this run; the registry environment row remains unchanged.
    environment.lean_path = vec![materialized.root().to_path_buf()];
    if pin.mode() == TrialMode::Incremental {
        let (profile, kernels) = environment.library_profile()?;
        environment.kernel_profile = profile;
        environment.kernels = kernels;
    }
    let base_verification = pin.base_verification().to_string();
    Ok(AdmittedTrial {
        selected,
        environment,
        materialized,
        base,
        base_verification,
        inclusion: evidence,
    })
}

/// Every selected sandbox command must carry the same exact immutable root once. The existing
/// pipeline combines trusted mount lists in several places; normalize only repeated exact RO
/// entries, then run the materializer's guard and the renderer's independent guard.
pub struct GuardedExecutor<'a> {
    pub inner: &'a dyn Executor,
    pub bundle: Option<&'a MaterializedDependencies>,
}

#[async_trait]
impl Executor for GuardedExecutor<'_> {
    async fn run(
        &self,
        mut cmd: Command,
        log: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) -> anyhow::Result<Outcome> {
        ensure!(!cmd.network, "private dependency commands are offline");
        cmd.strict_dependency_readback = true;
        if let Some(bundle) = self.bundle {
            let mut root_seen = false;
            cmd.ro.retain(|p| {
                if p == bundle.root() {
                    if root_seen {
                        false
                    } else {
                        root_seen = true;
                        true
                    }
                } else {
                    true
                }
            });
            private_dependencies::validate_reader(bundle, &cmd)?;
        }
        self.inner.run(cmd, log).await
    }
    async fn finish(&self, work: &Path) {
        self.inner.finish(work).await;
    }
    fn steps_at_once(&self) -> usize {
        self.inner.steps_at_once()
    }
    fn minimum_step_timeout(&self) -> Duration {
        self.inner.minimum_step_timeout()
    }
    fn sandbox(&self) -> String {
        self.inner.sandbox()
    }
    fn image(&self) -> String {
        self.inner.image()
    }
    fn host(&self) -> String {
        self.inner.host()
    }
}
