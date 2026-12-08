//! Trusted default-off selection of one exact private base capture, before pipeline dispatch.
//! No execution or persistence caller is installed here.

use std::time::Duration;

use qed_core::db::dependency_base_capture::resolve_owner;
use qed_core::db::registry::CandidateInput;
use qed_verify::{env::Environment, spec::Spec};
use sqlx::PgPool;
use uuid::Uuid;

use crate::config::Config;

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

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
    let capture = config.dependency_base_capture.as_ref()?;
    let Spec::Pair(pair) = spec else {
        return None;
    };
    if pair.source != "verification-requests"
        || pair.external_id != candidate.id.to_string()
        || pair.origin.is_some()
        || !env.packages.is_empty()
    {
        return None;
    }
    let fingerprint = pair.replay_input_sha256().ok()?;
    if !capture.matches(
        &config.executor,
        &env.id,
        &config.verify_image,
        env.images.get("verify").map(String::as_str),
        &fingerprint,
    ) {
        return None;
    }
    // The batch API writes all PairSpec replay fields and does not put an origin in the spec.
    // Its optional provenance is a separate batch item field. Reconstruct that exact JSON
    // from the loaded spec, omitting only the absent optional origin.
    let raw = batch_json(spec)?;
    match tokio::time::timeout(
        LOOKUP_TIMEOUT,
        resolve_owner(pool, capture, candidate, job, run, &config.worker_id, &raw),
    )
    .await
    {
        Ok(Ok(owner)) => owner,
        _ => {
            // No owner, anchor coordinates, request source or SQL arguments in this log.
            tracing::warn!(
                "private base capture owner lookup did not complete; using ordinary verification"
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
        let invalid = Config::from_env_values(|name| match name {
            "DATABASE_URL" => Some("postgres://localhost/unused".into()),
            "QED_DEPENDENCY_BASE_CAPTURE" => Some("on".into()),
            _ => None,
        });
        assert!(invalid.is_err());
    }
}
