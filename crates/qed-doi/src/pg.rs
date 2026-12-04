//! `DoiStore` on PostgreSQL, over the table of `migrations/0201_trust_dois.sql`.
//!
//! The queries name only the `dois` table; `tests/schema.rs` fails when they name another.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::error::DoiError;
use crate::record::{EntryKind, EntryRef};
use crate::store::{DoiRow, DoiState, DoiStore, Inserted};

const COLUMNS: &str = "id, doi, entry_kind, entry_id, subject, state, attempts, next_attempt_at, \
                       lease_expires_at, last_error, reserved_at, registered_at";

#[derive(Debug, Clone)]
pub struct PgDoiStore {
    pool: PgPool,
}

impl PgDoiStore {
    pub fn new(pool: PgPool) -> PgDoiStore {
        PgDoiStore { pool }
    }
}

fn row(r: &PgRow) -> Result<DoiRow, DoiError> {
    let kind: String = r.try_get("entry_kind")?;
    let state: String = r.try_get("state")?;
    Ok(DoiRow {
        id: r.try_get("id")?,
        doi: r.try_get("doi")?,
        entry: EntryRef {
            kind: EntryKind::parse(&kind)
                .ok_or_else(|| DoiError::Store(format!("unknown entry_kind {kind:?}")))?,
            id: r.try_get("entry_id")?,
            subject: r.try_get("subject")?,
        },
        state: DoiState::parse(&state)
            .ok_or_else(|| DoiError::Store(format!("unknown state {state:?}")))?,
        attempts: r.try_get("attempts")?,
        next_attempt_at: r.try_get("next_attempt_at")?,
        lease_expires_at: r.try_get("lease_expires_at")?,
        last_error: r.try_get("last_error")?,
        reserved_at: r.try_get("reserved_at")?,
        registered_at: r.try_get("registered_at")?,
    })
}

#[async_trait]
impl DoiStore for PgDoiStore {
    async fn by_entry(&self, entry: &EntryRef) -> Result<Option<DoiRow>, DoiError> {
        sqlx::query(&format!(
            "select {COLUMNS} from dois where entry_kind = $1 and entry_id = $2 and subject = $3"
        ))
        .bind(entry.kind.as_str())
        .bind(entry.id)
        .bind(&entry.subject)
        .fetch_optional(&self.pool)
        .await?
        .as_ref()
        .map(row)
        .transpose()
    }

    async fn by_doi(&self, doi: &str) -> Result<Option<DoiRow>, DoiError> {
        sqlx::query(&format!("select {COLUMNS} from dois where doi = $1"))
            .bind(doi.to_lowercase())
            .fetch_optional(&self.pool)
            .await?
            .as_ref()
            .map(row)
            .transpose()
    }

    async fn insert_reserved(
        &self,
        entry: &EntryRef,
        doi: &str,
        now: DateTime<Utc>,
    ) -> Result<Inserted, DoiError> {
        let inserted = sqlx::query(&format!(
            "insert into dois (id, doi, entry_kind, entry_id, subject, state, attempts, \
                               next_attempt_at, reserved_at, updated_at) \
             values ($1, $2, $3, $4, $5, 'reserved', 0, $6, $6, $6) \
             on conflict do nothing \
             returning {COLUMNS}"
        ))
        .bind(Uuid::new_v4())
        .bind(doi)
        .bind(entry.kind.as_str())
        .bind(entry.id)
        .bind(&entry.subject)
        .bind(now)
        .fetch_optional(&self.pool)
        .await?;
        if let Some(r) = inserted {
            return Ok(Inserted::Reserved(row(&r)?));
        }
        match self.by_entry(entry).await? {
            Some(existing) => Ok(Inserted::EntryHasDoi(existing)),
            None => Ok(Inserted::DoiTaken),
        }
    }

    async fn requeue_failed(
        &self,
        id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<Option<DoiRow>, DoiError> {
        sqlx::query(
            "update dois set state = 'reserved', next_attempt_at = $2, lease_expires_at = null, \
                             updated_at = $2 \
             where id = $1 and state = 'failed'",
        )
        .bind(id)
        .bind(now)
        .execute(&self.pool)
        .await?;
        sqlx::query(&format!("select {COLUMNS} from dois where id = $1"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .as_ref()
            .map(row)
            .transpose()
    }

    async fn claim_due(
        &self,
        now: DateTime<Utc>,
        limit: u32,
        lease_until: DateTime<Utc>,
    ) -> Result<Vec<DoiRow>, DoiError> {
        let rows = sqlx::query(&format!(
            "update dois set lease_expires_at = $3, updated_at = $1 \
             where id in (select id from dois \
                          where state = 'reserved' and next_attempt_at <= $1 \
                            and (lease_expires_at is null or lease_expires_at < $1) \
                          order by next_attempt_at, reserved_at \
                          limit $2 \
                          for update skip locked) \
             returning {COLUMNS}"
        ))
        .bind(now)
        .bind(i64::from(limit))
        .bind(lease_until)
        .fetch_all(&self.pool)
        .await?;
        let mut claimed = rows.iter().map(row).collect::<Result<Vec<_>, _>>()?;
        claimed.sort_by_key(|r| (r.next_attempt_at, r.reserved_at));
        Ok(claimed)
    }

    async fn mark_registered(&self, id: Uuid, now: DateTime<Utc>) -> Result<(), DoiError> {
        sqlx::query(
            "update dois set state = 'registered', attempts = attempts + 1, registered_at = $2, \
                             lease_expires_at = null, last_error = null, updated_at = $2 \
             where id = $1 and state in ('reserved', 'failed')",
        )
        .bind(id)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn mark_retry(
        &self,
        id: Uuid,
        now: DateTime<Utc>,
        error: &str,
        retry_at: DateTime<Utc>,
    ) -> Result<(), DoiError> {
        sqlx::query(
            "update dois set attempts = attempts + 1, next_attempt_at = $3, lease_expires_at = null, \
                             last_error = $4, updated_at = $2 \
             where id = $1 and state = 'reserved'",
        )
        .bind(id)
        .bind(now)
        .bind(retry_at)
        .bind(error)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn mark_failed(&self, id: Uuid, now: DateTime<Utc>, error: &str) -> Result<(), DoiError> {
        sqlx::query(
            "update dois set state = 'failed', attempts = attempts + 1, lease_expires_at = null, \
                             last_error = $3, updated_at = $2 \
             where id = $1 and state = 'reserved'",
        )
        .bind(id)
        .bind(now)
        .bind(error)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn release(
        &self,
        id: Uuid,
        now: DateTime<Utc>,
        not_before: DateTime<Utc>,
    ) -> Result<(), DoiError> {
        sqlx::query(
            "update dois set next_attempt_at = $3, lease_expires_at = null, updated_at = $2 \
             where id = $1 and state = 'reserved'",
        )
        .bind(id)
        .bind(now)
        .bind(not_before)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
