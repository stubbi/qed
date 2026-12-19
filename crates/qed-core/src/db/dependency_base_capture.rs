//! Held operator-only selection of a fresh private base capture. The anchor identifies the
//! same existing private API owner, not proof coverage or dependency admission. No mutation.

use std::fmt;

use ed25519_dalek::VerifyingKey;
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
const IMAGE_REPOSITORY: &str = "ghcr.io/stubbi/qed-verify";
const MAX_CONFIG_BYTES: usize = 2048;
const MAX_TRIAL_CONFIG_BYTES: usize = 4096;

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
        Self::from_wire(parsed)
    }

    fn from_wire(parsed: WireConfig) -> anyhow::Result<Self> {
        anyhow::ensure!(
            parsed.environment == ENVIRONMENT
                && immutable_verify_image(&parsed.verify_image)
                && is_sha256(&parsed.pair_input_sha256)
                && is_sha256(&parsed.owner_anchor_attestation),
            "QED_DEPENDENCY_BASE_CAPTURE needs exact core environment, image and SHA-256 pins"
        );
        Ok(Self {
            owner_anchor_candidate: canonical_uuid(&parsed.owner_anchor_candidate).ok_or_else(
                || anyhow::anyhow!("QED_DEPENDENCY_BASE_CAPTURE needs canonical non-nil UUIDs"),
            )?,
            owner_anchor_verification: canonical_uuid(&parsed.owner_anchor_verification)
                .ok_or_else(|| {
                    anyhow::anyhow!("QED_DEPENDENCY_BASE_CAPTURE needs canonical non-nil UUIDs")
                })?,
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

/// QED's GitOps references may carry the canonical release tag as well as the digest.
/// Neither form is normalized: matching still compares the complete exact reference.
fn immutable_verify_image(image: &str) -> bool {
    let Some((name, digest)) = image.rsplit_once("@sha256:") else {
        return false;
    };
    if !is_sha256(digest) {
        return false;
    }
    if name == IMAGE_REPOSITORY {
        return true;
    }
    let Some(tag) = name
        .strip_prefix(IMAGE_REPOSITORY)
        .and_then(|suffix| suffix.strip_prefix(":main-"))
    else {
        return false;
    };
    let Some((utc, commit)) = tag.split_once('-') else {
        return false;
    };
    utc.len() == 14
        && utc.bytes().all(|b| b.is_ascii_digit())
        && chrono::NaiveDateTime::parse_from_str(utc, "%Y%m%d%H%M%S").is_ok()
        && commit.len() == 7
        && commit
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn canonical_uuid(text: &str) -> Option<Uuid> {
    let parsed = Uuid::parse_str(text).ok()?;
    (!parsed.is_nil() && parsed.to_string() == text).then_some(parsed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrialMode {
    Full,
    Incremental,
}

/// Exact operator trial pins; still only selection, not a verified dependency report or
/// permission to omit checks. The future dispatch must validate the pinned signed evidence.
#[derive(Clone)]
pub struct DependencyTrialConfig {
    eligibility: BaseCaptureConfig,
    mode: TrialMode,
    base_verification: Uuid,
    base_attestation_sha256: String,
    base_module_key: String,
    bundle_sha256: String,
    check_report_sha256: String,
    log_key: VerifyingKey,
}

impl fmt::Debug for DependencyTrialConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DependencyTrialConfig")
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireTrial {
    eligibility: WireConfig,
    mode: TrialMode,
    base_verification: String,
    base_attestation_sha256: String,
    base_module_key: String,
    bundle_sha256: String,
    check_report_sha256: String,
    log_key_hex: String,
}

impl DependencyTrialConfig {
    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(
            !raw.is_empty() && raw.len() <= MAX_TRIAL_CONFIG_BYTES,
            "QED_DEPENDENCY_TRIAL exceeds its configuration bound"
        );
        let w: WireTrial = serde_json::from_str(raw)
            .map_err(|_| anyhow::anyhow!("QED_DEPENDENCY_TRIAL must be exact JSON"))?;
        Self::from_wire(w)
    }

    fn from_wire(w: WireTrial) -> anyhow::Result<Self> {
        let eligibility = BaseCaptureConfig::from_wire(w.eligibility)
            .map_err(|_| anyhow::anyhow!("QED_DEPENDENCY_TRIAL eligibility is invalid"))?;
        anyhow::ensure!(
            is_sha256(&w.base_attestation_sha256)
                && is_sha256(&w.base_module_key)
                && is_sha256(&w.bundle_sha256)
                && is_sha256(&w.check_report_sha256)
                && is_sha256(&w.log_key_hex),
            "QED_DEPENDENCY_TRIAL needs exact SHA-256 pins and lowercase public-key hex"
        );
        let base_verification = canonical_uuid(&w.base_verification).ok_or_else(|| {
            anyhow::anyhow!("QED_DEPENDENCY_TRIAL needs a canonical non-nil base verification UUID")
        })?;
        let mut key_bytes = [0u8; 32];
        hex::decode_to_slice(&w.log_key_hex, &mut key_bytes).map_err(|_| {
            anyhow::anyhow!("QED_DEPENDENCY_TRIAL needs a 32-byte Ed25519 public key")
        })?;
        let log_key = VerifyingKey::from_bytes(&key_bytes).map_err(|_| {
            anyhow::anyhow!("QED_DEPENDENCY_TRIAL needs a valid Ed25519 public key")
        })?;
        anyhow::ensure!(
            !log_key.is_weak(),
            "QED_DEPENDENCY_TRIAL rejects a weak Ed25519 public key"
        );
        Ok(Self {
            eligibility,
            mode: w.mode,
            base_verification,
            base_attestation_sha256: w.base_attestation_sha256,
            base_module_key: w.base_module_key,
            bundle_sha256: w.bundle_sha256,
            check_report_sha256: w.check_report_sha256,
            log_key,
        })
    }

    pub fn eligibility(&self) -> &BaseCaptureConfig {
        &self.eligibility
    }
    pub fn mode(&self) -> TrialMode {
        self.mode
    }
    pub fn base_verification(&self) -> Uuid {
        self.base_verification
    }
    pub fn base_attestation_sha256(&self) -> &str {
        &self.base_attestation_sha256
    }
    pub fn base_module_key(&self) -> &str {
        &self.base_module_key
    }
    pub fn bundle_sha256(&self) -> &str {
        &self.bundle_sha256
    }
    pub fn check_report_sha256(&self) -> &str {
        &self.check_report_sha256
    }
    pub fn log_key(&self) -> &VerifyingKey {
        &self.log_key
    }
}

/// A deliberately bounded matched trial group. All entries use the same exact signed base,
/// private owner anchor, environment and verifier image. Only their distinct fresh pair
/// fingerprints and explicit modes can differ. One original object remains accepted.
#[derive(Clone)]
pub struct DependencyTrialAllowlist(Vec<DependencyTrialConfig>);

impl fmt::Debug for DependencyTrialAllowlist {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DependencyTrialAllowlist")
            .finish_non_exhaustive()
    }
}

impl DependencyTrialAllowlist {
    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        const MAX_ENTRIES: usize = 2;
        anyhow::ensure!(
            !raw.is_empty() && raw.len() <= MAX_TRIAL_CONFIG_BYTES * MAX_ENTRIES + 3,
            "QED_DEPENDENCY_TRIAL exceeds its allowlist bound"
        );
        let entries = if raw.trim_start().starts_with('[') {
            // Deserialize the typed array directly, preserving duplicate field rejection.
            let wire: Vec<WireTrial> = serde_json::from_str(raw)
                .map_err(|_| anyhow::anyhow!("QED_DEPENDENCY_TRIAL must be exact JSON"))?;
            anyhow::ensure!(
                (1..=MAX_ENTRIES).contains(&wire.len()),
                "QED_DEPENDENCY_TRIAL needs one or two exact entries"
            );
            wire.into_iter()
                .map(DependencyTrialConfig::from_wire)
                .collect::<anyhow::Result<Vec<_>>>()?
        } else {
            vec![DependencyTrialConfig::parse(raw)?]
        };
        if let [a, b] = entries.as_slice() {
            anyhow::ensure!(
                same_base(a, b),
                "QED_DEPENDENCY_TRIAL entries must use the same exact owner and base pins"
            );
            anyhow::ensure!(
                a.eligibility.pair_input_sha256 != b.eligibility.pair_input_sha256,
                "QED_DEPENDENCY_TRIAL entries overlap"
            );
        }
        Ok(Self(entries))
    }

    /// At most one configured entry can match this trusted context. Never choose by order.
    pub fn matching(
        &self,
        executor: &str,
        environment: &str,
        configured_image: &str,
        descriptor_image: Option<&str>,
        pair_input_sha256: &str,
    ) -> Option<&DependencyTrialConfig> {
        let mut matches = self.0.iter().filter(|cfg| {
            cfg.eligibility.matches(
                executor,
                environment,
                configured_image,
                descriptor_image,
                pair_input_sha256,
            )
        });
        let found = matches.next()?;
        matches.next().is_none().then_some(found)
    }
}

fn same_base(a: &DependencyTrialConfig, b: &DependencyTrialConfig) -> bool {
    let x = &a.eligibility;
    let y = &b.eligibility;
    x.owner_anchor_candidate == y.owner_anchor_candidate
        && x.owner_anchor_verification == y.owner_anchor_verification
        && x.owner_anchor_attestation == y.owner_anchor_attestation
        && x.environment == y.environment
        && x.verify_image == y.verify_image
        && a.base_verification == b.base_verification
        && a.base_attestation_sha256 == b.base_attestation_sha256
        && a.base_module_key == b.base_module_key
        && a.bundle_sha256 == b.bundle_sha256
        && a.check_report_sha256 == b.check_report_sha256
        && a.log_key.as_bytes() == b.log_key.as_bytes()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    None,
    Base,
    Trial,
    Conflict,
}

/// Both exact configurations are independently checked against the same loaded pair context.
/// An overlap never selects either mode and requires no DB or dependency fetch.
pub fn matching_selection(
    base: Option<&BaseCaptureConfig>,
    trial: Option<&DependencyTrialConfig>,
    executor: &str,
    environment: &str,
    configured_image: &str,
    descriptor_image: Option<&str>,
    pair_input_sha256: &str,
) -> Selection {
    let matches = |eligibility: &BaseCaptureConfig| {
        eligibility.matches(
            executor,
            environment,
            configured_image,
            descriptor_image,
            pair_input_sha256,
        )
    };
    match (
        base.is_some_and(matches),
        trial.is_some_and(|t| matches(t.eligibility())),
    ) {
        (false, false) => Selection::None,
        (true, false) => Selection::Base,
        (false, true) => Selection::Trial,
        (true, true) => Selection::Conflict,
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
        Subject::Export(_) => "export",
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
