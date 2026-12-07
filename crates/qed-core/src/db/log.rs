//! Signed heads of the log, the keys that sign them, and their Rekor anchors.

use sqlx::{PgPool, Row};

use crate::log::{Entry, PublishedKey, SignedHead};
use crate::rekor::AnchoredEntry;

pub async fn latest_entry(pool: &PgPool) -> anyhow::Result<Option<Entry>> {
    let r = sqlx::query("select seq, prev, attestation_sha256, entry_sha256 from log_entries order by seq desc limit 1")
        .fetch_optional(pool)
        .await?;
    r.map(|r| {
        Ok(Entry {
            seq: r.try_get::<i64, _>("seq")? as u64,
            prev: r.try_get("prev")?,
            attestation_sha256: r.try_get("attestation_sha256")?,
            entry_sha256: r.try_get("entry_sha256")?,
        })
    })
    .transpose()
}

pub async fn latest_head(pool: &PgPool) -> anyhow::Result<Option<SignedHead>> {
    let r =
        sqlx::query("select seq, head, key_id, signature from log_heads order by seq desc limit 1")
            .fetch_optional(pool)
            .await?;
    r.map(|r| {
        Ok(SignedHead {
            seq: r.try_get::<i64, _>("seq")? as u64,
            head: r.try_get("head")?,
            key_id: r.try_get("key_id")?,
            signature: r.try_get("signature")?,
        })
    })
    .transpose()
}

#[derive(Debug, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct HeadMetrics {
    pub seq: i64,
    pub signed_timestamp_seconds: i64,
    pub oldest_unsigned_timestamp_seconds: i64,
    pub oldest_unanchored_timestamp_seconds: i64,
}

/// Persisted timestamps of the newest signed head, the oldest entry it does not cover, and the
/// oldest signed head not anchored in Rekor.
pub async fn head_metrics(pool: &PgPool) -> Result<HeadMetrics, sqlx::Error> {
    sqlx::query_as(
        "with signed as (
             select seq, created_at from log_heads order by seq desc limit 1
         ), latest as (
             select coalesce((select seq from signed), 0) as seq,
                    coalesce((select floor(extract(epoch from created_at))::bigint from signed), 0)
                        as signed_timestamp_seconds
         )
         select latest.*, coalesce((
             select floor(extract(epoch from created_at))::bigint
             from log_entries where log_entries.seq > latest.seq order by seq limit 1
         ), 0) as oldest_unsigned_timestamp_seconds,
         coalesce((
             select floor(extract(epoch from h.created_at))::bigint from log_heads h
             where not exists (
                 select 1 from log_head_anchors a where a.seq = h.seq and a.service = 'rekor'
             )
             order by h.seq limit 1
         ), 0) as oldest_unanchored_timestamp_seconds
         from latest",
    )
    .fetch_one(pool)
    .await
}

pub async fn insert_head(pool: &PgPool, h: &SignedHead) -> anyhow::Result<bool> {
    let r = sqlx::query("insert into log_heads (seq, head, key_id, signature) values ($1, $2, $3, $4) on conflict (seq) do nothing")
        .bind(h.seq as i64)
        .bind(&h.head)
        .bind(&h.key_id)
        .bind(&h.signature)
        .execute(pool)
        .await?;
    Ok(r.rows_affected() == 1)
}

pub async fn publish_key(pool: &PgPool, k: &PublishedKey) -> anyhow::Result<()> {
    sqlx::query(
        "insert into signing_keys (key_id, algorithm, public_key, public_key_pem) values ($1, $2, $3, $4) on conflict (key_id) do nothing",
    )
    .bind(&k.key_id)
    .bind(&k.algorithm)
    .bind(&k.public_key)
    .bind(&k.public_key_pem)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn insert_anchor(pool: &PgPool, seq: u64, a: &AnchoredEntry) -> anyhow::Result<()> {
    sqlx::query(
        "insert into log_head_anchors (seq, service, url, entry_uuid, log_index, log_id, integrated_time, body, inclusion_proof,
                                       signed_entry_timestamp)
         values ($1, 'rekor', $2, $3, $4, $5, to_timestamp($6), $7, $8, $9) on conflict do nothing",
    )
    .bind(seq as i64)
    .bind(&a.url)
    .bind(&a.uuid)
    .bind(a.log_index as i64)
    .bind(&a.log_id)
    .bind(a.integrated_time as f64)
    .bind(&a.body)
    .bind(serde_json::to_value(&a.inclusion_proof)?)
    .bind(&a.signed_entry_timestamp)
    .execute(pool)
    .await?;
    Ok(())
}

/// Heads that were signed but not yet anchored.
pub async fn unanchored_heads(pool: &PgPool) -> anyhow::Result<Vec<SignedHead>> {
    let rows = sqlx::query(
        "select h.seq, h.head, h.key_id, h.signature from log_heads h
         where not exists (select 1 from log_head_anchors a where a.seq = h.seq and a.service = 'rekor') order by h.seq",
    )
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(SignedHead {
                seq: r.try_get::<i64, _>("seq")? as u64,
                head: r.try_get("head")?,
                key_id: r.try_get("key_id")?,
                signature: r.try_get("signature")?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn head_metrics_use_the_persisted_signing_time() -> anyhow::Result<()> {
        let Some(pool) = crate::db::testdb::pool().await else {
            return Ok(());
        };
        use super::{HeadMetrics, head_metrics};
        assert_eq!(head_metrics(&pool).await?, HeadMetrics::default());
        sqlx::query(
            "with fixture as (
                 insert into verifications
                     (verifier_version, started_at, finished_at, result, attestation, attestation_sha256)
                 select 'fixture', now(), now(), 'pass', '{}', n::text
                 from generate_series(1, 3) n
                 returning id, attestation_sha256
             )
             insert into log_entries
                 (seq, prev, verification_id, attestation_sha256, entry_sha256, created_at)
             select attestation_sha256::bigint, 'previous', id, attestation_sha256,
                    attestation_sha256, to_timestamp(1767456000 + attestation_sha256::bigint)
             from fixture",
        )
        .execute(&pool)
        .await?;
        assert_eq!(
            head_metrics(&pool).await?,
            HeadMetrics {
                oldest_unsigned_timestamp_seconds: 1_767_456_001,
                ..Default::default()
            }
        );
        for (seq, oldest) in [(1, 1_767_456_002), (3, 0)] {
            sqlx::query(
                "insert into log_heads (seq, head, key_id, signature, created_at)
                 values ($1, 'head', 'key', 'signature', to_timestamp(1767456100 + $1))",
            )
            .bind(seq)
            .execute(&pool)
            .await?;
            assert_eq!(
                head_metrics(&pool).await?,
                HeadMetrics {
                    seq,
                    signed_timestamp_seconds: 1_767_456_100 + seq,
                    oldest_unsigned_timestamp_seconds: oldest,
                    // No head is anchored, so the oldest unanchored is the first head signed.
                    oldest_unanchored_timestamp_seconds: 1_767_456_101,
                }
            );
        }
        Ok(())
    }
}
