//! Blob addresses covered by an independently pinned signed log prefix.

use std::collections::BTreeSet;

use anyhow::{Context, ensure};
use serde::Deserialize;
use sqlx::{PgConnection, types::Json};
use uuid::Uuid;

use crate::attestation::{Attestation, SCHEMA};
use crate::log::{Entry, SignedHead};
use crate::rekor::{AnchoredEntry, InclusionProof};

#[derive(sqlx::FromRow)]
struct HeadRow {
    head: String,
    key_id: String,
    signature: String,
    url: String,
    uuid: String,
    log_index: i64,
    log_id: String,
    integrated_time: i64,
    body: String,
    inclusion_proof: Json<InclusionProof>,
    signed_entry_timestamp: String,
}

/// The exact stored signed head and its recorded Rekor anchor.
pub async fn checkpoint(
    conn: &mut PgConnection,
    seq: u64,
) -> anyhow::Result<(SignedHead, AnchoredEntry)> {
    let row: HeadRow = sqlx::query_as(
        "select h.head, h.key_id, h.signature, a.url, a.entry_uuid as uuid,
                a.log_index, a.log_id, extract(epoch from a.integrated_time)::bigint as integrated_time,
                a.body, a.inclusion_proof, a.signed_entry_timestamp
         from log_heads h join log_head_anchors a on a.seq = h.seq and a.service = 'rekor'
         where h.seq = $1",
    )
    .bind(i64::try_from(seq)?)
    .fetch_optional(conn)
    .await?
    .context("the expected signed and anchored head was not found in the snapshot")?;
    Ok((
        SignedHead {
            seq,
            head: row.head,
            key_id: row.key_id,
            signature: row.signature,
        },
        AnchoredEntry {
            url: row.url,
            uuid: row.uuid,
            log_index: u64::try_from(row.log_index)?,
            log_id: row.log_id,
            integrated_time: row.integrated_time,
            body: row.body,
            inclusion_proof: row.inclusion_proof.0,
            signed_entry_timestamp: row.signed_entry_timestamp,
        },
    ))
}

#[derive(Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
struct StepLog {
    idx: u32,
    sha256: String,
    bytes: u64,
}

#[derive(sqlx::FromRow)]
struct EntryRow {
    seq: i64,
    prev: String,
    attestation_sha256: String,
    entry_sha256: String,
    verification_seal: String,
    attestation: serde_json::Value,
    run_id: Uuid,
    logs: Json<Vec<StepLog>>,
}

const PAGE_SIZE: i64 = 64;

/// Verify the chain to the given head and return sorted, unique stored-byte digests.
pub async fn blob_hashes(
    conn: &mut PgConnection,
    head: &SignedHead,
    max_objects: usize,
) -> anyhow::Result<BTreeSet<String>> {
    let expected_seq = i64::try_from(head.seq)?;
    ensure!(expected_seq > 0, "a positive log sequence is required");
    let mut objects = BTreeSet::new();
    let mut previous = None;
    let mut after = 0;
    while after < expected_seq {
        let page: Vec<EntryRow> = sqlx::query_as(
            "select e.seq, e.prev, e.attestation_sha256, e.entry_sha256,
                    v.attestation_sha256 as verification_seal, v.attestation, r.id as run_id,
                    coalesce((select jsonb_agg(jsonb_build_object('idx', s.idx, 'sha256', s.log_sha256,
                                     'bytes', s.log_stored_bytes) order by s.idx)
                              from run_steps s where s.run_id = r.id and s.log_sha256 is not null),
                             '[]'::jsonb) as logs
             from log_entries e join verifications v on v.id = e.verification_id
             join runs r on r.id = v.run_id and r.verification_id = v.id and r.state = 'finished'
             where e.seq > $1 and e.seq <= $2 order by e.seq limit $3",
        )
        .bind(after)
        .bind(expected_seq)
        .bind(PAGE_SIZE)
        .fetch_all(&mut *conn)
        .await?;
        ensure!(
            !page.is_empty(),
            "a finished verification is missing from the pinned prefix"
        );
        for row in page {
            let entry = Entry::next(previous.as_ref(), &row.attestation_sha256);
            ensure!(
                entry.seq == u64::try_from(row.seq)?
                    && entry.prev == row.prev
                    && entry.entry_sha256 == row.entry_sha256,
                "log entry {} does not match the chain",
                row.seq
            );
            for hash in referenced_objects(row)? {
                ensure!(
                    is_digest(&hash),
                    "entry {} has an invalid blob digest",
                    entry.seq
                );
                objects.insert(hash);
                ensure!(
                    objects.len() <= max_objects,
                    "backup manifest exceeds its object limit"
                );
            }
            after = i64::try_from(entry.seq)?;
            previous = Some(entry);
        }
    }
    ensure!(
        previous.is_some_and(|entry| entry.entry_sha256 == head.head),
        "the verified chain does not match the pinned head"
    );
    Ok(objects)
}

fn referenced_objects(row: EntryRow) -> anyhow::Result<Vec<String>> {
    let att: Attestation = serde_json::from_value(row.attestation)
        .ok()
        .with_context(|| format!("entry {} has an unsupported attestation", row.seq))?;
    ensure!(
        att.schema == SCHEMA
            && att.check_seal()
            && att.attestation_sha256 == row.attestation_sha256
            && att.attestation_sha256 == row.verification_seal
            && att.run.run_id.parse::<Uuid>().ok() == Some(row.run_id),
        "entry {} does not match its sealed verification",
        row.seq
    );
    let mut logs: Vec<StepLog> = att
        .steps
        .iter()
        .filter_map(|step| {
            step.log.as_ref().map(|log| StepLog {
                idx: step.idx,
                sha256: log.sha256.clone(),
                bytes: log.stored_bytes,
            })
        })
        .collect();
    logs.sort_unstable();
    ensure!(
        logs == row.logs.0,
        "entry {} has step logs that differ from its sealed attestation",
        row.seq
    );
    let hash = crate::sha256_hex(&att.canonical_bytes()?);
    Ok(std::iter::once(hash)
        .chain(
            att.evidence
                .exports
                .into_iter()
                .filter(|export| export.stored)
                .map(|export| export.sha256),
        )
        .chain(logs.into_iter().map(|log| log.sha256))
        .collect())
}

pub fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attestation::{ExportRef, tests::sample};
    use crate::db::{record, runs, testdb};
    use crate::log::LogSigner;
    use crate::run::LogRef;

    #[tokio::test]
    async fn the_manifest_covers_only_the_pinned_prefix_and_checks_step_logs() -> anyhow::Result<()>
    {
        let Some(pool) = testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return Ok(());
        };
        let mut att = sample();
        sqlx::query("insert into environments (id, toolchain) values ($1, $2)")
            .bind(&att.environment.id)
            .bind(&att.environment.toolchain)
            .execute(&pool)
            .await?;
        let run = Uuid::new_v4();
        att.run.run_id = run.to_string();
        let log_hash = crate::sha256_hex(b"first log");
        att.steps[0].log = Some(LogRef {
            sha256: log_hash.clone(),
            bytes: 9,
            stored_bytes: 9,
            truncated: false,
            stream_sha256: log_hash.clone(),
        });
        let export_hash = crate::sha256_hex(b"kept export");
        let export = ExportRef {
            role: "solution".into(),
            sha256: export_hash.clone(),
            bytes: 11,
            format_version: "1".into(),
            declarations: 0,
            stored: true,
        };
        att.evidence.exports.push(export.clone());
        att.evidence.exports.push(ExportRef {
            role: "challenge".into(),
            sha256: crate::sha256_hex(b"unstored export"),
            stored: false,
            ..export
        });
        let att = att.seal()?;
        runs::create_run(&pool, run, None, None, "pair", "qed", &att.environment.id).await?;
        runs::step_finished(&pool, run, &att.steps[0]).await?;
        let mut tx = pool.begin().await?;
        record::record(&mut tx, run, None, None, &att, &[], &[]).await?;
        tx.commit().await?;
        let digest: String =
            sqlx::query_scalar("select entry_sha256 from log_entries where seq = 1")
                .fetch_one(&pool)
                .await?;
        let head = LogSigner::generate().sign_head(1, &digest);

        let later_run = Uuid::new_v4();
        let mut later = sample();
        later.run.run_id = later_run.to_string();
        let later = later.seal()?;
        runs::create_run(
            &pool,
            later_run,
            None,
            None,
            "pair",
            "qed",
            &later.environment.id,
        )
        .await?;
        let mut tx = pool.begin().await?;
        record::record(&mut tx, later_run, None, None, &later, &[], &[]).await?;
        tx.commit().await?;

        let mut connection = pool.acquire().await?;
        assert!(checkpoint(&mut connection, 1).await.is_err());
        assert_eq!(
            blob_hashes(&mut connection, &head, 3).await?,
            BTreeSet::from([
                crate::sha256_hex(&att.canonical_bytes()?),
                export_hash,
                log_hash
            ]),
        );
        assert!(blob_hashes(&mut connection, &head, 2).await.is_err());
        sqlx::query("update run_steps set log_sha256 = $2 where run_id = $1")
            .bind(run)
            .bind(crate::sha256_hex(b"other log"))
            .execute(&mut *connection)
            .await?;
        assert!(blob_hashes(&mut connection, &head, 3).await.is_err());
        Ok(())
    }
}
