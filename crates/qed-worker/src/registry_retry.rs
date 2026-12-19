//! Record capture recovery independently of proof verdicts and bound recapture
//! admission to the exact surviving public source and active worker policy.
use std::{sync::Arc, time::Duration};

use qed_core::db::{
    jobs::Job,
    package_capture_retry::{self, CaptureAttempt, RetryProfile},
    registry::CandidateInput,
};
use qed_verify::{env::Environment, spec::Spec};
use serde_json::Value;
use sqlx::{Acquire, Postgres, Transaction};
use tokio::sync::watch;
use uuid::Uuid;

use crate::{app::App, metrics, registry_packages::RegistryRuntime};

pub async fn authorized(
    app: &App,
    job: &Job,
    marker: &Value,
    input: CandidateInput,
    spec: &Spec,
    env: &Environment,
) -> anyhow::Result<bool> {
    let (Some(runtime), Spec::Project(project), Some(id)) = (
        app.registry_packages.as_ref(),
        spec,
        marker.as_str().and_then(|id| id.parse::<Uuid>().ok()),
    ) else {
        return Ok(false);
    };
    let Some(rule) = runtime.select(&app.pool, input, project, env).await? else {
        return Ok(false);
    };
    let digest = runtime.profile().build.digest()?;
    let verifier = crate::refusal::verifier(app);
    package_capture_retry::authorized_job(
        &app.pool,
        RetryProfile {
            policy: &runtime.policy,
            profile_sha256: &digest,
            verifier: &verifier,
        },
        id,
        job.id,
        input,
        &env.id,
        rule,
    )
    .await
}

/// Record the capture marker of a passing run in `tx`. A capture the capture policy refused is
/// recorded under `verifier`, the verifier this worker runs (`crate::refusal::verifier`).
pub async fn record_marker(
    tx: &mut Transaction<'_, Postgres>,
    runtime: &RegistryRuntime,
    verifier: &str,
    attempt: CaptureAttempt<'_>,
) -> Option<Uuid> {
    let materializing = attempt.materializing;
    let refused = attempt.refused;
    let verification = attempt.verification_id;
    let result = async {
        let digest = runtime.profile().build.digest()?;
        let mut savepoint = tx.begin().await?;
        let recorded = package_capture_retry::record_attempt(
            &mut savepoint,
            RetryProfile {
                policy: &runtime.policy,
                profile_sha256: &digest,
                verifier,
            },
            attempt,
        )
        .await;
        match recorded {
            Ok(marker) => {
                savepoint.commit().await?;
                Ok::<_, anyhow::Error>(marker)
            }
            Err(error) => {
                savepoint.rollback().await?;
                Err(error)
            }
        }
    }
    .await;
    match result {
        Ok(Some(marker)) => {
            if refused {
                metrics::registry_capture_outcome("refused", 1);
            } else if !materializing {
                metrics::registry_capture_outcome("capture_fault", 1);
            }
            Some(marker)
        }
        Ok(None) => None,
        Err(error) => {
            metrics::registry_capture_outcome("ledger_fault", 1);
            tracing::warn!(%verification, %error, "registry capture recovery marker could not be recorded");
            None
        }
    }
}

pub async fn finish_marker(app: &App, marker: Uuid, verification: Uuid, stored: bool) {
    let result =
        package_capture_retry::finish_attempt(&app.pool, marker, verification, stored).await;
    match result {
        Ok(true) => {
            metrics::registry_capture_outcome(if stored { "captured" } else { "storage_fault" }, 1);
        }
        Ok(false) => {
            metrics::registry_capture_outcome("ledger_fault", 1);
            tracing::warn!(%verification, "registry capture recovery marker no longer current");
        }
        Err(error) => {
            metrics::registry_capture_outcome("ledger_fault", 1);
            tracing::warn!(%verification, %error, "registry capture recovery marker could not be updated");
        }
    }
}

pub async fn retry_loop(app: Arc<App>, mut stop: watch::Receiver<bool>) {
    let Some(runtime) = app.registry_packages.as_ref() else {
        return;
    };
    metrics::init_registry_capture_outcomes();
    let digest = match runtime.profile().build.digest() {
        Ok(digest) => digest,
        Err(error) => {
            tracing::error!(%error, "registry recapture profile invalid");
            return;
        }
    };
    let verifier = crate::refusal::verifier(&app);
    let profile = RetryProfile {
        policy: &runtime.policy,
        profile_sha256: &digest,
        verifier: &verifier,
    };
    let mut interval = tokio::time::interval(Duration::from_secs(60));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            _ = interval.tick() => {
                match package_capture_retry::schedule(&app.pool, profile).await {
                    Ok(tick) => {
                        for (outcome, n) in [
                            ("recapture_queued",tick.queued),
                            ("recovered",tick.recovered),
                            ("exhausted",tick.exhausted),
                            ("ineligible",tick.ineligible),
                        ] {
                            if n > 0 { metrics::registry_capture_outcome(outcome,n); }
                        }
                        if tick != Default::default() {
                            tracing::info!(?tick, "registry capture recovery advanced");
                        }
                    }
                    Err(error) => {
                        metrics::registry_capture_outcome("ledger_fault",1);
                        tracing::warn!(%error, "registry capture recovery tick failed");
                    }
                }
            }
        }
    }
}
