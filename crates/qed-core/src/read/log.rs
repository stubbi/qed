//! The attestation log: hash-chained entries and signed heads.
//!
//! Heads are read as `jsonb` so that fields the engine adds (the Sigstore Rekor entry of a signed
//! head, for one) show up without a change here.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

/// One log entry with a short description of its verification. A private run is in the log by
/// its hashes only: its verification, result and subject read as `None` and `private`.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Entry {
    pub seq: i64,
    pub prev: String,
    pub verification_id: Option<Uuid>,
    pub attestation_sha256: String,
    pub entry_sha256: String,
    pub created_at: DateTime<Utc>,
    pub result: String,
    pub project_slug: Option<String>,
    pub label: Option<String>,
    pub fixture: bool,
    /// Whether the entry seals a publication record instead of an attestation (ADR 0045).
    pub publication: bool,
}

const ENTRY_SELECT: &str = "
    select le.seq, le.prev, case when v.visibility = 'public' then le.verification_id end as verification_id,
           le.attestation_sha256, le.entry_sha256, le.created_at,
           case when v.visibility = 'public' then v.result else 'private' end as result,
           case when v.visibility = 'public' then p.slug end as project_slug,
           case when v.visibility = 'public' then coalesce(b.commit, c.external_id) end as label,
           (v.visibility = 'public' and coalesce(v.attestation->>'fixture', 'false') = 'true') as fixture,
           exists (select 1 from publication_records pr where pr.verification_id = le.verification_id) as publication
    from log_entries le
    join verifications v on v.id = le.verification_id
    left join builds b on b.id = v.build_id
    left join candidates c on c.id = v.candidate_id
    left join projects p on p.id = coalesce(b.project_id, c.project_id)";

/// Entries before `before` (exclusive), newest first.
pub async fn entries(
    pool: &PgPool,
    before: Option<i64>,
    limit: i64,
) -> Result<Vec<Entry>, sqlx::Error> {
    let sql = format!(
        "{ENTRY_SELECT} where ($1::bigint is null or le.seq < $1) order by le.seq desc limit $2"
    );
    sqlx::query_as(&sql)
        .bind(before)
        .bind(limit)
        .fetch_all(pool)
        .await
}

/// Entries after `after` (exclusive), oldest first, for clients that copy the log.
pub async fn entries_after(
    pool: &PgPool,
    after: i64,
    limit: i64,
) -> Result<Vec<Entry>, sqlx::Error> {
    let sql = format!("{ENTRY_SELECT} where le.seq > $1 order by le.seq limit $2");
    sqlx::query_as(&sql)
        .bind(after)
        .bind(limit)
        .fetch_all(pool)
        .await
}

/// One entry by its sequence number.
pub async fn entry(pool: &PgPool, seq: i64) -> Result<Option<Entry>, sqlx::Error> {
    let sql = format!("{ENTRY_SELECT} where le.seq = $1");
    sqlx::query_as(&sql).bind(seq).fetch_optional(pool).await
}

/// The number of entries and the highest sequence number.
pub async fn size(pool: &PgPool) -> Result<(i64, Option<i64>), sqlx::Error> {
    sqlx::query_as("select count(*), max(seq) from log_entries")
        .fetch_one(pool)
        .await
}

/// A signed head, with the fields QED knows pulled out and the whole row kept.
#[derive(Debug, Clone, Serialize)]
pub struct Head {
    pub seq: i64,
    pub head: String,
    pub key_id: String,
    pub signature: String,
    pub created_at: Option<String>,
    pub rekor: Option<Rekor>,
    pub row: serde_json::Value,
}

/// Where a signed head was recorded in Sigstore's public transparency log.
#[derive(Debug, Clone, Serialize)]
pub struct Rekor {
    pub log_index: i64,
    pub uuid: Option<String>,
    pub integrated_time: Option<i64>,
    pub log_id: Option<String>,
    pub url: Option<String>,
}

impl Head {
    fn from_row(row: serde_json::Value) -> Option<Head> {
        let seq = super::ji64(&row, "seq")?;
        let rekor = rekor_of(&row);
        Some(Head {
            seq,
            head: super::jstr(&row, "head").unwrap_or_default(),
            key_id: super::jstr(&row, "key_id").unwrap_or_default(),
            signature: super::jstr(&row, "signature").unwrap_or_default(),
            created_at: super::jstr(&row, "created_at"),
            rekor,
            row,
        })
    }
    /// The bytes that were signed: `qed-log-head/v1\n{seq}\n{head}`.
    pub fn message(&self) -> String {
        format!("qed-log-head/v1\n{}\n{}", self.seq, self.head)
    }
}

/// Read a head's Rekor entry: the `rekor` object the queries here build from `log_head_anchors`,
/// or columns `rekor_log_index`, `rekor_uuid`, `rekor_integrated_time` as the fixtures write them.
fn rekor_of(row: &serde_json::Value) -> Option<Rekor> {
    let obj = row.get("rekor").filter(|v| v.is_object());
    let get_i = |k: &str| {
        obj.and_then(|o| super::ji64(o, k))
            .or_else(|| super::ji64(row, &format!("rekor_{k}")))
    };
    let get_s = |k: &str| {
        obj.and_then(|o| super::jstr(o, k))
            .or_else(|| super::jstr(row, &format!("rekor_{k}")))
    };
    let log_index = get_i("log_index").or_else(|| get_i("logIndex"))?;
    Some(Rekor {
        log_index,
        uuid: get_s("uuid").or_else(|| get_s("entry_uuid")),
        integrated_time: get_i("integrated_time"),
        log_id: get_s("log_id"),
        url: get_s("url"),
    })
}

/// The newest signed head.
pub async fn latest_head(pool: &PgPool) -> Result<Option<Head>, sqlx::Error> {
    let row: Option<serde_json::Value> = sqlx::query_scalar(
        "select to_jsonb(h.*) || coalesce((
            select jsonb_build_object('rekor', jsonb_build_object(
                'log_index', a.log_index, 'uuid', a.entry_uuid, 'log_id', a.log_id,
                'integrated_time', extract(epoch from a.integrated_time)::bigint))
            from log_head_anchors a where a.seq = h.seq and a.service = 'rekor'), '{}'::jsonb)
         from log_heads h order by seq desc limit 1",
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(Head::from_row))
}

/// The first signed head at or after `seq`: the head that covers that entry.
pub async fn head_covering(pool: &PgPool, seq: i64) -> Result<Option<Head>, sqlx::Error> {
    let row: Option<serde_json::Value> = sqlx::query_scalar(
        "select to_jsonb(h.*) || coalesce((
            select jsonb_build_object('rekor', jsonb_build_object(
                'log_index', a.log_index, 'uuid', a.entry_uuid, 'log_id', a.log_id,
                'integrated_time', extract(epoch from a.integrated_time)::bigint))
            from log_head_anchors a where a.seq = h.seq and a.service = 'rekor'), '{}'::jsonb)
         from log_heads h where seq >= $1 order by seq limit 1",
    )
    .bind(seq)
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(Head::from_row))
}

/// Recent signed heads, newest first.
pub async fn heads(pool: &PgPool, limit: i64) -> Result<Vec<Head>, sqlx::Error> {
    let rows: Vec<serde_json::Value> = sqlx::query_scalar(
        "select to_jsonb(h.*) || coalesce((
            select jsonb_build_object('rekor', jsonb_build_object(
                'log_index', a.log_index, 'uuid', a.entry_uuid, 'log_id', a.log_id,
                'integrated_time', extract(epoch from a.integrated_time)::bigint))
            from log_head_anchors a where a.seq = h.seq and a.service = 'rekor'), '{}'::jsonb)
         from log_heads h order by seq desc limit $1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().filter_map(Head::from_row).collect())
}

/// The bytes an entry's hash covers, as the prototype log defined them:
/// the canonical JSON `{"attestation_sha256":…,"prev":…,"seq":…}`.
pub fn entry_preimage(seq: i64, prev: &str, attestation_sha256: &str) -> String {
    serde_json::json!({"attestation_sha256": attestation_sha256, "prev": prev, "seq": seq})
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rekor_from_columns_or_object() {
        let a = serde_json::json!({"seq": 3, "head": "ab", "key_id": "k", "signature": "s", "rekor_log_index": 42});
        assert_eq!(Head::from_row(a).unwrap().rekor.unwrap().log_index, 42);
        let b = serde_json::json!({"seq": 3, "head": "ab", "key_id": "k", "signature": "s", "rekor": {"log_index": 7, "uuid": "u"}});
        let r = Head::from_row(b).unwrap().rekor.unwrap();
        assert_eq!((r.log_index, r.uuid.as_deref()), (7, Some("u")));
        let c = serde_json::json!({"seq": 3, "head": "ab", "key_id": "k", "signature": "s"});
        assert!(Head::from_row(c).unwrap().rekor.is_none());
    }

    #[test]
    fn preimage_is_sorted_compact_json() {
        assert_eq!(
            entry_preimage(1, "00", "ff"),
            r#"{"attestation_sha256":"ff","prev":"00","seq":1}"#
        );
    }
}
