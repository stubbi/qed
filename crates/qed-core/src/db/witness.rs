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

/// Verify a signed witness run, compare it with QED's latest public run of the same subject, and
/// store both. This is what `POST /api/v1/witness-runs` calls. A private run is never compared:
/// the comparison would show its verdicts and hashes.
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
         where v.subject_sha256 = $1 and v.runner = 'qed' and v.visibility = 'public'
         order by v.finished_at desc limit 1",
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attestation::tests::sample;
    use crate::log::key_id;
    use crate::witness::{SCHEMA, WitnessRun, declarations_sha256, generate_key, sign};
    use base64::Engine;

    /// A witness's signed run of the sample subject.
    fn signed_run(key: &ed25519_dalek::SigningKey, at: &str) -> (SignedWitnessRun, Witness) {
        let kid = key_id(&key.verifying_key());
        let mut a = sample();
        a.run.runner = kid.clone();
        a.run.operated_by = "witness".into();
        a.evidence.declarations.sha256 = declarations_sha256(&[]).unwrap();
        let a = a.seal().unwrap();
        let payload = WitnessRun {
            schema: SCHEMA.into(),
            witness: kid.clone(),
            subject_sha256: a.subject.digest().unwrap(),
            attestation: a,
            declarations: vec![],
            submitted_at: at.into(),
        };
        let w = Witness {
            key_id: kid,
            display_name: "Ada".into(),
            url: None,
            public_key: base64::engine::general_purpose::STANDARD
                .encode(key.verifying_key().as_bytes()),
            operated_by_qed: false,
        };
        (sign(key, payload).unwrap(), w)
    }

    async fn qed_verification(pool: &PgPool, subject: &str, visibility: &str) -> Uuid {
        let mut a = sample();
        a.run.run_id = Uuid::new_v4().to_string();
        let a = a.seal().unwrap();
        sqlx::query_scalar(
            "insert into verifications (verifier_version, started_at, finished_at, result, attestation, attestation_sha256,
                                        runner, subject_sha256, visibility)
             values ('test', now(), now(), 'pass', $1, $2, 'qed', $3, $4) returning id",
        )
        .bind(serde_json::to_value(&a).unwrap())
        .bind(&a.attestation_sha256)
        .bind(subject)
        .bind(visibility)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    /// A private run is logged by its hashes only. Comparing a witness's run with it would show
    /// the witness, and whoever reads the comparison, the private run's verdicts and hashes.
    #[tokio::test]
    async fn a_witness_run_is_never_compared_with_a_private_verification() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let key = generate_key();
        let (first, w) = signed_run(&key, "2026-12-02T12:00:00Z");
        register(&pool, &w).await.unwrap();
        let subject = first.payload.subject_sha256.clone();
        qed_verification(&pool, &subject, "private").await;

        let (id, agreement) = submit(&pool, &first).await.unwrap();
        assert!(agreement.is_none(), "compared with a private run");
        let (vid, verdict): (Option<Uuid>, String) =
            sqlx::query_as("select verification_id, agreement from witness_runs where id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!((vid, verdict.as_str()), (None, "no_qed_run"));

        // A public run of the same subject is the one compared, even when a private one is newer.
        let public = qed_verification(&pool, &subject, "public").await;
        qed_verification(&pool, &subject, "private").await;
        let (second, _) = signed_run(&key, "2026-12-02T13:00:00Z");
        let (id, agreement) = submit(&pool, &second).await.unwrap();
        assert!(agreement.is_some());
        let vid: Option<Uuid> =
            sqlx::query_scalar("select verification_id from witness_runs where id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(vid, Some(public));
    }
}
