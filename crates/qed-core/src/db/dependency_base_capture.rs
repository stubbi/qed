//! Held operator-only selection of a fresh private base capture. The anchor identifies the
//! same existing private API owner, not proof coverage or dependency admission. No mutation.

use std::fmt;

use serde::Deserialize;
use serde_json::Value;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::attestation::{Attestation, SCHEMA, Subject};
use crate::db::dependency_evidence::MAX_ATTESTATION_BYTES;
use crate::db::registry::CandidateInput;
use crate::module::is_sha256;
use crate::run::RunResult;

const ENVIRONMENT: &str = "v4.33.1-core";
const IMAGE_PREFIX: &str = "ghcr.io/stubbi/qed-verify@sha256:";
const MAX_CONFIG_BYTES: usize = 2048;

/// Exact held selector configuration. No token, owner ID, request field, wildcard or mutable
/// image tag. Debug never emits the private anchor or input pins.
#[derive(Clone, PartialEq, Eq)]
pub struct BaseCaptureConfig {
    owner_anchor_candidate: Uuid,
    owner_anchor_verification: Uuid,
    owner_anchor_attestation: String,
    environment: String,
    verify_image: String,
    pair_input_sha256: String,
}

impl fmt::Debug for BaseCaptureConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BaseCaptureConfig").finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireConfig {
    owner_anchor_candidate: String,
    owner_anchor_verification: String,
    owner_anchor_attestation: String,
    environment: String,
    verify_image: String,
    pair_input_sha256: String,
}

impl BaseCaptureConfig {
    /// An unset variable means off; a set variable must be one complete strict JSON object.
    /// Error messages never reproduce the operator's private configuration.
    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(
            !raw.is_empty() && raw.len() <= MAX_CONFIG_BYTES,
            "QED_DEPENDENCY_BASE_CAPTURE exceeds its configuration bound"
        );
        let parsed: WireConfig = serde_json::from_str(raw)
            .map_err(|_| anyhow::anyhow!("QED_DEPENDENCY_BASE_CAPTURE must be exact JSON"))?;
        let uuid = |text: &str| -> anyhow::Result<Uuid> {
            let parsed = Uuid::parse_str(text).map_err(|_| {
                anyhow::anyhow!("QED_DEPENDENCY_BASE_CAPTURE needs canonical UUIDs")
            })?;
            anyhow::ensure!(
                !parsed.is_nil() && parsed.to_string() == text,
                "QED_DEPENDENCY_BASE_CAPTURE needs canonical non-nil UUIDs"
            );
            Ok(parsed)
        };
        anyhow::ensure!(
            parsed.environment == ENVIRONMENT
                && parsed
                    .verify_image
                    .strip_prefix(IMAGE_PREFIX)
                    .is_some_and(is_sha256)
                && is_sha256(&parsed.pair_input_sha256)
                && is_sha256(&parsed.owner_anchor_attestation),
            "QED_DEPENDENCY_BASE_CAPTURE needs exact core environment, image and SHA-256 pins"
        );
        Ok(Self {
            owner_anchor_candidate: uuid(&parsed.owner_anchor_candidate)?,
            owner_anchor_verification: uuid(&parsed.owner_anchor_verification)?,
            owner_anchor_attestation: parsed.owner_anchor_attestation,
            environment: parsed.environment,
            verify_image: parsed.verify_image,
            pair_input_sha256: parsed.pair_input_sha256,
        })
    }

    /// The cheap selector must match all trusted context pins before any database lookup.
    /// The caller computes the pair fingerprint from the loaded PairSpec, never a request flag.
    pub fn matches(
        &self,
        executor: &str,
        environment: &str,
        configured_image: &str,
        descriptor_image: Option<&str>,
        pair_input_sha256: &str,
    ) -> bool {
        executor == "kube"
            && environment == self.environment
            && configured_image == self.verify_image
            && descriptor_image == Some(self.verify_image.as_str())
            && pair_input_sha256 == self.pair_input_sha256
    }
}

#[derive(FromRow)]
struct Anchor {
    owner: Uuid,
    attestation: Option<Value>,
    run: Uuid,
    kind: String,
    subject_sha256: Option<String>,
    environment: Option<String>,
}

// One read snapshot: both the historical anchor and the exact current destination must belong
// to the same private batch owner. Anchor job + candidate + run must match independently.
// The fresh job is still claimed by this worker, current generation and exact input bytes.
// No arbitrary UUID from the request establishes owner authority.
const OWNER_SQL: &str =
    "select c.owner_id as owner, ar.id as run, av.kind,
            case when octet_length(av.attestation::text) <= $9 then av.attestation end as attestation,
            case when octet_length(av.subject_sha256) = 64 then av.subject_sha256 end as subject_sha256,
            case when octet_length(av.environment_id) <= 512 then av.environment_id end as environment
     from candidates ac
     join verification_batch_items ai on ai.candidate_id = ac.id
     join verification_batches ab on ab.id = ai.batch_id and ab.owner_id = ac.owner_id
     join jobs aj on aj.id = ai.job_id and aj.state = 'done' and aj.kind = 'verify'
          and aj.payload->>'candidate' = ac.id::text and aj.payload->>'via' = 'verification-batch'
          and coalesce(aj.payload->>'input_generation','0') = ac.input_generation::text
     join verifications av on av.id = $2 and av.candidate_id = ac.id
          and av.attestation_sha256 = $3 and av.runner = 'qed' and av.result = 'pass'
          and av.visibility = 'private' and av.candidate_input_generation = ac.input_generation
          and (av.owner_id is null or av.owner_id = ac.owner_id)
     join runs ar on ar.id = av.run_id and ar.verification_id = av.id
          and ar.candidate_id = ac.id and ar.job_id = aj.id and ar.state = 'finished'
          and ar.runner = 'qed' and ar.result = 'pass' and ar.visibility = 'private'
          and ar.kind = av.kind and ar.environment_id = av.environment_id
          and ar.subject_sha256 = av.subject_sha256 and (ar.owner_id is null or ar.owner_id = ac.owner_id)
     join candidates c on c.id = $4 and c.id <> ac.id and c.owner_id = ac.owner_id
     join verification_batch_items i on i.candidate_id = c.id and i.job_id = $6
     join verification_batches b on b.id = i.batch_id and b.owner_id = c.owner_id
     join verification_clients vc on vc.owner_id = b.owner_id and vc.enabled
          and $8 = any(vc.environments)
     join jobs j on j.id = i.job_id and j.state = 'running' and j.kind = 'verify'
          and j.payload->>'candidate' = c.id::text and j.payload->>'via' = 'verification-batch'
          and coalesce(j.payload->>'input_generation','0') = c.input_generation::text
          and j.locked_by = $10 and j.lease_expires_at > statement_timestamp()
     join runs r on r.id = $7 and r.candidate_id = c.id and r.job_id = j.id
          and r.kind = 'pair' and r.state = 'running' and r.verification_id is null
          and r.runner = 'qed' and r.visibility = 'private' and r.environment_id = $8
          and (r.owner_id is null or r.owner_id = c.owner_id)
     where ac.id = $1 and ac.owner_id is not null and ac.visibility = 'private'
       and ac.source_id = 'verification-requests' and ac.external_id = ac.id::text
       and ac.project_id is null
       and c.visibility = 'private' and c.source_id = 'verification-requests'
       and c.external_id = c.id::text and c.project_id is null and c.kind = 'pair'
       and c.state = 'running' and c.input_generation = $5
       and c.payload->>'environment' = $8 and c.payload->'spec' = $11
       and not exists (select 1 from run_steps s where s.run_id = r.id)";

/// Resolve the same owner as the exact private anchor, after the trusted worker has matched
/// the environment, image and fingerprint pins with BaseCaptureConfig::matches.
/// The expected_batch_spec is the loaded PairSpec's exact batch JSON representation, from the
/// trusted pipeline, so a changed candidate cannot match merely by reusing its generation.
/// Returns an owner only for this current job snapshot, not a reusable authorization token.
pub async fn resolve_owner(
    pool: &PgPool,
    config: &BaseCaptureConfig,
    candidate: CandidateInput,
    job: Uuid,
    run: Uuid,
    worker_id: &str,
    expected_batch_spec: &Value,
) -> anyhow::Result<Option<Uuid>> {
    let anchor: Option<Anchor> = sqlx::query_as(OWNER_SQL)
        .bind(config.owner_anchor_candidate)
        .bind(config.owner_anchor_verification)
        .bind(&config.owner_anchor_attestation)
        .bind(candidate.id)
        .bind(candidate.generation)
        .bind(job)
        .bind(run)
        .bind(&config.environment)
        .bind(MAX_ATTESTATION_BYTES)
        .bind(worker_id)
        .bind(expected_batch_spec)
        .fetch_optional(pool)
        .await?;
    let Some(anchor) = anchor else {
        return Ok(None);
    };
    let raw = anchor
        .attestation
        .ok_or_else(|| anyhow::anyhow!("private anchor attestation exceeds its bound"))?;
    let att: Attestation = serde_json::from_value(raw.clone())
        .map_err(|_| anyhow::anyhow!("private anchor attestation has an invalid shape"))?;
    let kind = match &att.subject {
        Subject::Pair(_) => "pair",
        Subject::Project(_) | Subject::Source(_) => "project",
    };
    anyhow::ensure!(
        serde_json::to_value(&att).ok().as_ref() == Some(&raw)
            && att.schema == SCHEMA
            && att.research_dependency.is_none()
            && att.check_seal()
            && att.attestation_sha256 == config.owner_anchor_attestation
            && att.run.runner == "qed"
            && att.run.operated_by == "qed"
            && att.run.run_id == anchor.run.to_string()
            && att.claim.result == RunResult::Pass
            && RunResult::of_steps(&att.steps) == RunResult::Pass
            && kind == anchor.kind
            && anchor.environment.as_deref() == Some(&att.environment.id)
            && anchor.subject_sha256.is_some()
            && att.subject.digest().ok() == anchor.subject_sha256,
        "private owner anchor does not hold its exact sealed QED result"
    );
    Ok(Some(anchor.owner))
}

#[cfg(test)]
mod tests;
