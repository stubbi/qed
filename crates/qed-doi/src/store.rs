//! The `dois` table as a port, and an in-memory implementation of it.
//!
//! A DOI is written here as `reserved` before anything is sent to DataCite. From then on the
//! suffix belongs to its entry: a failed or uncertain registration is retried with the same DOI.

use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::error::DoiError;
use crate::record::EntryRef;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoiState {
    /// In our table, not yet confirmed by DataCite.
    Reserved,
    /// DataCite confirmed it as findable.
    Registered,
    /// Gave up after a refusal or too many attempts. `DoiService::reserve` queues it again.
    Failed,
}

impl DoiState {
    pub fn as_str(self) -> &'static str {
        match self {
            DoiState::Reserved => "reserved",
            DoiState::Registered => "registered",
            DoiState::Failed => "failed",
        }
    }

    pub fn parse(value: &str) -> Option<DoiState> {
        match value {
            "reserved" => Some(DoiState::Reserved),
            "registered" => Some(DoiState::Registered),
            "failed" => Some(DoiState::Failed),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoiRow {
    pub id: Uuid,
    pub doi: String,
    pub entry: EntryRef,
    pub state: DoiState,
    pub attempts: i32,
    pub next_attempt_at: DateTime<Utc>,
    pub lease_expires_at: Option<DateTime<Utc>>,
    /// `code: message` of the last failed attempt.
    pub last_error: Option<String>,
    pub reserved_at: DateTime<Utc>,
    pub registered_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inserted {
    Reserved(DoiRow),
    /// The entry already has a DOI; nothing was written.
    EntryHasDoi(DoiRow),
    /// Another entry holds this DOI; draw another suffix.
    DoiTaken,
}

#[async_trait]
pub trait DoiStore: Send + Sync {
    async fn by_entry(&self, entry: &EntryRef) -> Result<Option<DoiRow>, DoiError>;

    async fn by_doi(&self, doi: &str) -> Result<Option<DoiRow>, DoiError>;

    async fn insert_reserved(
        &self,
        entry: &EntryRef,
        doi: &str,
        now: DateTime<Utc>,
    ) -> Result<Inserted, DoiError>;

    /// A failed DOI becomes reserved and due now. Rows in other states are returned unchanged.
    async fn requeue_failed(
        &self,
        id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<Option<DoiRow>, DoiError>;

    /// Up to `limit` reserved rows due at `now` and not claimed by another worker, oldest first,
    /// each claimed until `lease_until`.
    async fn claim_due(
        &self,
        now: DateTime<Utc>,
        limit: u32,
        lease_until: DateTime<Utc>,
    ) -> Result<Vec<DoiRow>, DoiError>;

    /// DataCite confirmed the DOI. Applies to reserved and failed rows.
    async fn mark_registered(&self, id: Uuid, now: DateTime<Utc>) -> Result<(), DoiError>;

    /// One more attempt failed; try again at `retry_at`. Applies to reserved rows only.
    async fn mark_retry(
        &self,
        id: Uuid,
        now: DateTime<Utc>,
        error: &str,
        retry_at: DateTime<Utc>,
    ) -> Result<(), DoiError>;

    /// One more attempt failed and the DOI waits for someone to requeue it. Reserved rows only.
    async fn mark_failed(&self, id: Uuid, now: DateTime<Utc>, error: &str) -> Result<(), DoiError>;

    /// Hand a claim back without counting an attempt, due again at `not_before`.
    async fn release(
        &self,
        id: Uuid,
        now: DateTime<Utc>,
        not_before: DateTime<Utc>,
    ) -> Result<(), DoiError>;
}

#[derive(Debug, Default)]
pub struct MemoryDoiStore {
    rows: Mutex<Vec<DoiRow>>,
}

impl MemoryDoiStore {
    pub fn new() -> MemoryDoiStore {
        MemoryDoiStore::default()
    }

    fn rows(&self) -> MutexGuard<'_, Vec<DoiRow>> {
        self.rows.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn all(&self) -> Vec<DoiRow> {
        self.rows().clone()
    }

    fn update(&self, id: Uuid, f: impl FnOnce(&mut DoiRow)) -> Result<(), DoiError> {
        let mut rows = self.rows();
        match rows.iter_mut().find(|r| r.id == id) {
            Some(row) => {
                f(row);
                Ok(())
            }
            None => Err(DoiError::Store(format!("no DOI row {id}"))),
        }
    }
}

#[async_trait]
impl DoiStore for MemoryDoiStore {
    async fn by_entry(&self, entry: &EntryRef) -> Result<Option<DoiRow>, DoiError> {
        Ok(self.rows().iter().find(|r| &r.entry == entry).cloned())
    }

    async fn by_doi(&self, doi: &str) -> Result<Option<DoiRow>, DoiError> {
        Ok(self.rows().iter().find(|r| r.doi == doi).cloned())
    }

    async fn insert_reserved(
        &self,
        entry: &EntryRef,
        doi: &str,
        now: DateTime<Utc>,
    ) -> Result<Inserted, DoiError> {
        let mut rows = self.rows();
        if let Some(existing) = rows.iter().find(|r| &r.entry == entry) {
            return Ok(Inserted::EntryHasDoi(existing.clone()));
        }
        if rows.iter().any(|r| r.doi == doi) {
            return Ok(Inserted::DoiTaken);
        }
        let row = DoiRow {
            id: Uuid::new_v4(),
            doi: doi.to_string(),
            entry: entry.clone(),
            state: DoiState::Reserved,
            attempts: 0,
            next_attempt_at: now,
            lease_expires_at: None,
            last_error: None,
            reserved_at: now,
            registered_at: None,
        };
        rows.push(row.clone());
        Ok(Inserted::Reserved(row))
    }

    async fn requeue_failed(
        &self,
        id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<Option<DoiRow>, DoiError> {
        let mut rows = self.rows();
        Ok(rows.iter_mut().find(|r| r.id == id).map(|row| {
            if row.state == DoiState::Failed {
                row.state = DoiState::Reserved;
                row.next_attempt_at = now;
                row.lease_expires_at = None;
            }
            row.clone()
        }))
    }

    async fn claim_due(
        &self,
        now: DateTime<Utc>,
        limit: u32,
        lease_until: DateTime<Utc>,
    ) -> Result<Vec<DoiRow>, DoiError> {
        let mut rows = self.rows();
        let mut due: Vec<&mut DoiRow> = rows
            .iter_mut()
            .filter(|r| {
                r.state == DoiState::Reserved
                    && r.next_attempt_at <= now
                    && r.lease_expires_at.is_none_or(|l| l < now)
            })
            .collect();
        due.sort_by_key(|r| (r.next_attempt_at, r.reserved_at));
        Ok(due
            .into_iter()
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .map(|r| {
                r.lease_expires_at = Some(lease_until);
                r.clone()
            })
            .collect())
    }

    async fn mark_registered(&self, id: Uuid, now: DateTime<Utc>) -> Result<(), DoiError> {
        self.update(id, |r| {
            if r.state != DoiState::Registered {
                r.state = DoiState::Registered;
                r.attempts += 1;
                r.registered_at = Some(now);
                r.lease_expires_at = None;
                r.last_error = None;
            }
        })
    }

    async fn mark_retry(
        &self,
        id: Uuid,
        _now: DateTime<Utc>,
        error: &str,
        retry_at: DateTime<Utc>,
    ) -> Result<(), DoiError> {
        self.update(id, |r| {
            if r.state == DoiState::Reserved {
                r.attempts += 1;
                r.next_attempt_at = retry_at;
                r.lease_expires_at = None;
                r.last_error = Some(error.to_string());
            }
        })
    }

    async fn mark_failed(
        &self,
        id: Uuid,
        _now: DateTime<Utc>,
        error: &str,
    ) -> Result<(), DoiError> {
        self.update(id, |r| {
            if r.state == DoiState::Reserved {
                r.state = DoiState::Failed;
                r.attempts += 1;
                r.lease_expires_at = None;
                r.last_error = Some(error.to_string());
            }
        })
    }

    async fn release(
        &self,
        id: Uuid,
        _now: DateTime<Utc>,
        not_before: DateTime<Utc>,
    ) -> Result<(), DoiError> {
        self.update(id, |r| {
            if r.state == DoiState::Reserved {
                r.next_attempt_at = not_before;
                r.lease_expires_at = None;
            }
        })
    }
}
