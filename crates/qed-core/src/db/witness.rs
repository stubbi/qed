//! Registered witnesses and the runs they submit.

use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::attestation::Attestation;
use crate::witness::{
    Agreement, DeclarationHashes, Refusal, SignedWitnessRun, Witness, agreement, payload_sha256,
    verify_submission,
};

pub async fn register(pool: &PgPool, w: &Witness) -> anyhow::Result<()> {
    sqlx::query(
        "insert into witnesses (key_id, display_name, url, public_key, operated_by_qed) values ($1, $2, $3, $4, $5)
         on conflict (key_id) do update set display_name = excluded.display_name, url = excluded.url",
    )
    .bind(&w.key_id)
    .bind(&w.display_name)
    .bind(&w.url)
    .bind(&w.public_key)
    .bind(w.operated_by_qed)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn find(pool: &PgPool, key_id: &str) -> anyhow::Result<Option<Witness>> {
    let r = sqlx::query("select key_id, display_name, url, public_key, operated_by_qed from witnesses where key_id = $1 and revoked_at is null")
        .bind(key_id)
        .fetch_optional(pool)
        .await?;
    r.map(|r| {
        Ok(Witness {
            key_id: r.try_get("key_id")?,
            display_name: r.try_get("display_name")?,
            url: r.try_get("url")?,
            public_key: r.try_get("public_key")?,
            operated_by_qed: r.try_get("operated_by_qed")?,
        })
    })
    .transpose()
}

/// Why `POST /api/v1/witness-runs` refused a submission: an error code and a message for the caller.
#[derive(Debug, thiserror::Error)]
pub enum SubmitError {
    #[error("unknown_witness: no registered witness has key {0}; register the public key first")]
    UnknownWitness(String),
    #[error("refused: {0}")]
    Refused(#[from] Refusal),
    #[error("duplicate: this submission was received before")]
    Duplicate,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl SubmitError {
    pub fn code(&self) -> &'static str {
        match self {
            SubmitError::UnknownWitness(_) => "unknown_witness",
            SubmitError::Refused(_) => "refused",
            SubmitError::Duplicate => "duplicate",
            SubmitError::Other(_) => "internal",
        }
    }
}

/// Verify a signed witness run, compare it with QED's latest run of the same subject, and store
/// both. This is what `POST /api/v1/witness-runs` calls.
pub async fn submit(
    pool: &PgPool,
    sub: &SignedWitnessRun,
) -> Result<(Uuid, Option<Agreement>), SubmitError> {
    let w = find(pool, &sub.payload.witness)
        .await?
        .ok_or_else(|| SubmitError::UnknownWitness(sub.payload.witness.clone()))?;
    verify_submission(sub, &w)?;
    let digest = payload_sha256(&sub.payload).map_err(|e| anyhow::anyhow!(e))?;
    let qed = sqlx::query(
        "select v.id, v.attestation from verifications v
         where v.subject_sha256 = $1 and v.runner = 'qed' order by v.finished_at desc limit 1",
    )
    .bind(&sub.payload.subject_sha256)
    .fetch_optional(pool)
    .await
    .map_err(anyhow::Error::from)?;
    let (vid, agreement_v, verdict) = match qed {
        Some(r) => {
            let vid: Uuid = r.try_get("id").map_err(anyhow::Error::from)?;
            let att: Attestation =
                serde_json::from_value(r.try_get("attestation").map_err(anyhow::Error::from)?)
                    .map_err(anyhow::Error::from)?;
            let decls = declarations_of(pool, vid).await?;
            let a = agreement(
                &att,
                &decls,
                &sub.payload.attestation,
                &sub.payload.declarations,
            );
            let verdict = serde_json::to_value(a.verdict)
                .map_err(anyhow::Error::from)?
                .as_str()
                .unwrap_or("disagree")
                .to_string();
            (Some(vid), Some(a), verdict)
        }
        None => (None, None, "no_qed_run".to_string()),
    };
    let r = sqlx::query(
        "insert into witness_runs (witness_key_id, subject_sha256, verification_id, submission, submission_sha256, signature,
                                   attestation_sha256, result, agreement, agreement_detail)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) on conflict (submission_sha256) do nothing returning id",
    )
    .bind(&w.key_id)
    .bind(&sub.payload.subject_sha256)
    .bind(vid)
    .bind(serde_json::to_value(&sub.payload).map_err(anyhow::Error::from)?)
    .bind(&digest)
    .bind(&sub.signature)
    .bind(&sub.payload.attestation.attestation_sha256)
    .bind(sub.payload.attestation.claim.result.as_str())
    .bind(&verdict)
    .bind(serde_json::to_value(&agreement_v).map_err(anyhow::Error::from)?)
    .fetch_optional(pool)
    .await
    .map_err(anyhow::Error::from)?;
    let id: Uuid = r
        .ok_or(SubmitError::Duplicate)?
        .try_get("id")
        .map_err(anyhow::Error::from)?;
    Ok((id, agreement_v))
}

/// The declarations QED recorded for a verification, as witnesses compare them.
pub async fn declarations_of(
    pool: &PgPool,
    verification_id: Uuid,
) -> anyhow::Result<Vec<DeclarationHashes>> {
    let rows = sqlx::query(
        "select name, kind, type_sha256, coalesce(statement_sha256, '') as statement_sha256, axioms from declarations where verification_id = $1",
    )
    .bind(verification_id)
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(DeclarationHashes {
                name: r.try_get("name")?,
                kind: r.try_get("kind")?,
                type_sha256: r.try_get("type_sha256")?,
                statement_sha256: r.try_get("statement_sha256")?,
                axioms: r.try_get("axioms")?,
            })
        })
        .collect()
}
