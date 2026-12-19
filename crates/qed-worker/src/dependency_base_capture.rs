//! Trusted default-off selection of one exact private base capture, before pipeline dispatch.
//! No execution or persistence caller is installed here.

use std::time::Duration;

use qed_core::db::dependency_base_capture::{
    BaseCaptureConfig, DependencyTrialConfig, Selection, matching_selection, resolve_owner,
};
use qed_core::db::registry::CandidateInput;
use qed_verify::{env::Environment, spec::Spec};
use sqlx::PgPool;
use uuid::Uuid;

use crate::config::Config;

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

/// Check both exact configured selectors before any database read. Neither is selected on
/// overlap, even if their private owner anchors differ. The caller may stop before dispatch.
fn selection<'a>(
    config: &'a Config,
    env: &Environment,
    spec: &Spec,
    candidate: CandidateInput,
) -> (Selection, Option<&'a DependencyTrialConfig>) {
    if config.dependency_base_capture.is_none() && config.dependency_trial.is_none() {
        return (Selection::None, None);
    }
    let Spec::Pair(pair) = spec else {
        return (Selection::None, None);
    };
    if pair.source != "verification-requests"
        || pair.external_id != candidate.id.to_string()
        || pair.origin.is_some()
        || !env.packages.is_empty()
    {
        return (Selection::None, None);
    }
    let Ok(fingerprint) = pair.replay_input_sha256() else {
        return (Selection::None, None);
    };
    let descriptor_image = env.images.get("verify").map(String::as_str);
    let trial = config.dependency_trial.as_ref().and_then(|allowed| {
        allowed.matching(
            &config.executor,
            &env.id,
            &config.verify_image,
            descriptor_image,
            &fingerprint,
        )
    });
    let selected = matching_selection(
        config.dependency_base_capture.as_ref(),
        trial,
        &config.executor,
        &env.id,
        &config.verify_image,
        descriptor_image,
        &fingerprint,
    );
    (selected, trial)
}

pub fn conflicting(
    config: &Config,
    env: &Environment,
    spec: &Spec,
    candidate: CandidateInput,
) -> bool {
    selection(config, env, spec, candidate).0 == Selection::Conflict
}

/// Whether a private base capture or trial selector names this pair at all (a pair group runs
/// such a pair alone, ADR 0046).
pub fn selects(config: &Config, env: &Environment, spec: &Spec, candidate: CandidateInput) -> bool {
    !matches!(selection(config, env, spec, candidate).0, Selection::None)
}

/// Only a matching, explicitly configured pair in the exact core verifier image can trigger
/// the scoped read. A mismatch or lookup fault selects the ordinary pipeline before dispatch.
/// The owner is resolved from the existing private anchor and the current batch, not input JSON.
pub async fn select(
    config: &Config,
    pool: &PgPool,
    env: &Environment,
    spec: &Spec,
    candidate: CandidateInput,
    job: Uuid,
    run: Uuid,
) -> Option<Uuid> {
    match selection(config, env, spec, candidate).0 {
        Selection::Base => (),
        Selection::Conflict => {
            tracing::warn!("private base capture and trial selectors overlap; neither is selected");
            return None;
        }
        _ => return None,
    }
    resolve(
        config,
        pool,
        config.dependency_base_capture.as_ref()?,
        spec,
        candidate,
        job,
        run,
    )
    .await
}

/// Selected owner and exact requested trial pins. This is not admission or check-coverage
/// authority; the caller must independently verify the signed report before starting the trial.
pub struct SelectedTrial<'a> {
    pub owner: Uuid,
    pub config: &'a DependencyTrialConfig,
}

pub async fn select_trial<'a>(
    config: &'a Config,
    pool: &PgPool,
    env: &Environment,
    spec: &Spec,
    candidate: CandidateInput,
    job: Uuid,
    run: Uuid,
) -> Option<SelectedTrial<'a>> {
    let (selected, trial) = selection(config, env, spec, candidate);
    match selected {
        Selection::Trial => (),
        Selection::Conflict => {
            tracing::warn!("private base capture and trial selectors overlap; neither is selected");
            return None;
        }
        _ => return None,
    }
    let trial = trial?;
    let owner = resolve(config, pool, trial.eligibility(), spec, candidate, job, run).await?;
    Some(SelectedTrial {
        owner,
        config: trial,
    })
}

async fn resolve(
    config: &Config,
    pool: &PgPool,
    eligibility: &BaseCaptureConfig,
    spec: &Spec,
    candidate: CandidateInput,
    job: Uuid,
    run: Uuid,
) -> Option<Uuid> {
    // The batch API writes all PairSpec replay fields and does not put an origin in the spec.
    // Its optional provenance is a separate batch item field. Reconstruct that exact JSON
    // from the loaded spec, omitting only the absent optional origin.
    let raw = batch_json(spec)?;
    match tokio::time::timeout(
        LOOKUP_TIMEOUT,
        resolve_owner(
            pool,
            eligibility,
            candidate,
            job,
            run,
            &config.worker_id,
            &raw,
        ),
    )
    .await
    {
        Ok(Ok(owner)) => owner,
        _ => {
            // No owner, anchor coordinates, request source or SQL arguments in this log.
            tracing::warn!(
                "private dependency owner lookup did not complete; using ordinary verification"
            );
            None
        }
    }
}

fn batch_json(spec: &Spec) -> Option<serde_json::Value> {
    let mut raw = serde_json::to_value(spec).ok()?;
    raw.as_object_mut()?.remove("origin");
    Some(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_batch_spec_round_trip_matches_what_the_api_stores() {
        let raw = json!({
           "kind":"pair","source":"verification-requests","external_id":Uuid::new_v4().to_string(),
           "challenge":[{"module":"A","path":"A.lean","text":"theorem t : True := True.intro"}],
           "solution":{"module":"QedSubmission","path":"Proof.lean","text":"import A
        theorem solution : True := True.intro"},
           "target":"t","target_module":"A","candidates":["solution"],"style":"statement","theorem_names":[]
        });
        let spec: Spec = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(batch_json(&spec), Some(raw));
    }

    #[test]
    fn operator_config_defaults_off_and_rejects_non_json() {
        let base = Config::from_env_values(|name| match name {
            "DATABASE_URL" => Some("postgres://localhost/unused".into()),
            _ => None,
        })
        .unwrap();
        assert!(base.dependency_base_capture.is_none());
        assert!(base.dependency_trial.is_none());
        let invalid = Config::from_env_values(|name| match name {
            "DATABASE_URL" => Some("postgres://localhost/unused".into()),
            "QED_DEPENDENCY_BASE_CAPTURE" => Some("on".into()),
            _ => None,
        });
        assert!(invalid.is_err());
    }
}
