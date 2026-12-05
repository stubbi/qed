//! Reserving DOIs and registering them in batches.
//!
//! The order of writes leaves nothing unknown. The worker reserves a DOI in our table when an
//! entry's verification passes. A batch then sends each reserved DOI to DataCite. A success marks
//! it registered. An answer that never arrived leaves it reserved, and the next batch sends the
//! same DOI again with PUT, which DataCite treats as the same registration. No path mints a second
//! suffix for an entry that has one.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use tracing::{error, info, warn};

use crate::error::{DoiError, ErrorBody};
use crate::record::{EntryKind, EntryRecord, EntryRef, EntryStatus, datacite_attributes};
use crate::registrar::DoiRegistrar;
use crate::store::{DoiRow, DoiState, DoiStore, Inserted};
use crate::suffix::{doi_suffix, month_code};

/// Draws before giving up on finding a free suffix. With a million DOIs in one month, 16 taken
/// draws in a row happen with probability (10^6 / 2^25)^16, below 10^-24.
const MAX_DRAWS: u32 = 16;

/// Where the batch reads what it registers. The worker implements it from the registry tables.
#[async_trait]
pub trait EntrySource: Send + Sync {
    /// The entry as it stands now, or `None` when QED has no such entry.
    async fn describe(&self, entry: &EntryRef) -> Result<Option<EntryRecord>, DoiError>;
}

#[derive(Debug, Clone)]
pub struct ServiceConfig {
    /// `https://qedsquare.com`; DOIs resolve to `{origin}/doi/{doi}`.
    pub origin: String,
    pub batch_size: u32,
    /// Attempts before a DOI that keeps getting no answer is marked failed.
    pub max_attempts: i32,
    /// How long one batch holds its claim on a row.
    pub lease: Duration,
    pub backoff_base: Duration,
    pub backoff_max: Duration,
    /// The wait after a 429 without `Retry-After`.
    pub rate_limit_pause: Duration,
}

impl Default for ServiceConfig {
    fn default() -> ServiceConfig {
        ServiceConfig {
            origin: "https://qedsquare.com".into(),
            batch_size: 100,
            max_attempts: 8,
            lease: Duration::from_secs(600),
            backoff_base: Duration::from_secs(60),
            backoff_max: Duration::from_secs(6 * 3600),
            rate_limit_pause: Duration::from_secs(60),
        }
    }
}

/// What one batch did, for the job log and metrics.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BatchReport {
    pub claimed: usize,
    pub registered: Vec<String>,
    pub retrying: Vec<(String, ErrorBody)>,
    pub failed: Vec<(String, ErrorBody)>,
    /// Related works left out of a registered record because their identifiers were not valid.
    pub skipped_relations: Vec<(String, ErrorBody)>,
    /// Set when DataCite asked for a pause and the batch stopped early.
    pub stopped: Option<ErrorBody>,
}

pub struct DoiService {
    store: Arc<dyn DoiStore>,
    registrar: Arc<dyn DoiRegistrar>,
    config: ServiceConfig,
}

enum Outcome {
    Registered,
    Retry(DoiError),
    Failed(DoiError),
    /// Stop the batch and hand back every claim from this row on.
    Stop(DoiError, Duration),
}

impl DoiService {
    pub fn new(
        store: Arc<dyn DoiStore>,
        registrar: Arc<dyn DoiRegistrar>,
        config: ServiceConfig,
    ) -> DoiService {
        DoiService {
            store,
            registrar,
            config,
        }
    }

    /// The DOI of `entry`, reserved now if it has none. Idempotent: an entry keeps the DOI it was
    /// given first, and a failed one is queued again. Call it when a verification of the entry
    /// passes.
    pub async fn reserve(
        &self,
        entry: &EntryRef,
        status: EntryStatus,
        now: DateTime<Utc>,
    ) -> Result<DoiRow, DoiError> {
        status.ensure_verified()?;
        check_subject(entry)?;
        if let Some(row) = self.store.by_entry(entry).await? {
            return self.requeue_if_failed(row, now).await;
        }
        let prefix = self.registrar.prefix();
        for _ in 0..MAX_DRAWS {
            let doi = format!("{prefix}/{}", doi_suffix(now)?);
            match self.store.insert_reserved(entry, &doi, now).await? {
                Inserted::Reserved(row) => {
                    info!(doi = %row.doi, entry = %entry, "doi reserved");
                    return Ok(row);
                }
                Inserted::EntryHasDoi(row) => return self.requeue_if_failed(row, now).await,
                Inserted::DoiTaken => continue,
            }
        }
        Err(DoiError::SuffixSpaceCrowded {
            attempts: MAX_DRAWS,
            month: month_code(now),
        })
    }

    async fn requeue_if_failed(&self, row: DoiRow, now: DateTime<Utc>) -> Result<DoiRow, DoiError> {
        if row.state != DoiState::Failed {
            return Ok(row);
        }
        self.store
            .requeue_failed(row.id, now)
            .await?
            .ok_or_else(|| DoiError::Store(format!("the row of {} disappeared", row.doi)))
    }

    /// Send up to `batch_size` reserved DOIs to the registrar, one at a time.
    ///
    /// Returns an error only when the registrar refuses QED's credentials, after handing every
    /// claim back unchanged. Every other failure is recorded on its row and in the report.
    pub async fn register_due(
        &self,
        source: &dyn EntrySource,
        now: DateTime<Utc>,
    ) -> Result<BatchReport, DoiError> {
        let claimed = self
            .store
            .claim_due(now, self.config.batch_size, after(now, self.config.lease))
            .await?;
        let mut report = BatchReport {
            claimed: claimed.len(),
            ..BatchReport::default()
        };
        for (i, row) in claimed.iter().enumerate() {
            match self.register_one(row, source, &mut report).await {
                Outcome::Registered => {
                    self.store.mark_registered(row.id, now).await?;
                    info!(doi = %row.doi, entry = %row.entry, "doi registered");
                    report.registered.push(row.doi.clone());
                }
                Outcome::Retry(e) => {
                    let retry_at = after(now, self.backoff(row.attempts));
                    self.store
                        .mark_retry(row.id, now, &stored_error(&e), retry_at)
                        .await?;
                    warn!(doi = %row.doi, code = e.code(), error = %e, %retry_at, "doi registration will be retried");
                    report.retrying.push((row.doi.clone(), e.body()));
                }
                Outcome::Failed(e) => {
                    self.store
                        .mark_failed(row.id, now, &stored_error(&e))
                        .await?;
                    error!(doi = %row.doi, code = e.code(), error = %e, "doi registration failed");
                    report.failed.push((row.doi.clone(), e.body()));
                }
                Outcome::Stop(e, pause) => {
                    for rest in &claimed[i..] {
                        self.store.release(rest.id, now, after(now, pause)).await?;
                    }
                    if matches!(e, DoiError::Unauthorized { .. }) {
                        error!(code = e.code(), error = %e, "doi batch stopped");
                        return Err(e);
                    }
                    warn!(code = e.code(), error = %e, "doi batch paused");
                    report.stopped = Some(e.body());
                    break;
                }
            }
        }
        Ok(report)
    }

    async fn register_one(
        &self,
        row: &DoiRow,
        source: &dyn EntrySource,
        report: &mut BatchReport,
    ) -> Outcome {
        let record = match source.describe(&row.entry).await {
            Ok(Some(record)) => record,
            Ok(None) => {
                return Outcome::Failed(DoiError::EntryMissing {
                    entry: row.entry.to_string(),
                });
            }
            Err(e) => return self.retry_or_fail(row, e),
        };
        let mapped = match datacite_attributes(&row.doi, &self.config.origin, &row.entry, &record) {
            Ok(mapped) => mapped,
            Err(e) => return Outcome::Failed(e),
        };
        for skipped in &mapped.skipped {
            warn!(doi = %row.doi, code = skipped.code(), error = %skipped, "related work left out");
            report
                .skipped_relations
                .push((row.doi.clone(), skipped.body()));
        }
        match self.registrar.register(&mapped.attributes).await {
            Ok(_) => Outcome::Registered,
            Err(e @ DoiError::Unauthorized { .. }) => Outcome::Stop(e, Duration::ZERO),
            Err(DoiError::RateLimited { retry_after }) => Outcome::Stop(
                DoiError::RateLimited { retry_after },
                retry_after.unwrap_or(self.config.rate_limit_pause),
            ),
            Err(e) => self.retry_or_fail(row, e),
        }
    }

    fn retry_or_fail(&self, row: &DoiRow, e: DoiError) -> Outcome {
        if e.is_retryable() && row.attempts + 1 < self.config.max_attempts {
            Outcome::Retry(e)
        } else {
            Outcome::Failed(e)
        }
    }

    /// `backoff_base * 2^attempts`, at most `backoff_max`.
    fn backoff(&self, attempts: i32) -> Duration {
        let factor = 1u32 << attempts.clamp(0, 20);
        self.config
            .backoff_base
            .checked_mul(factor)
            .unwrap_or(self.config.backoff_max)
            .min(self.config.backoff_max)
    }
}

fn check_subject(entry: &EntryRef) -> Result<(), DoiError> {
    let hex = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    let (ok, expected) = match entry.kind {
        EntryKind::Theorem => (
            entry.subject.len() == 64 && hex(&entry.subject),
            "a statement SHA-256 (64 lower-case hexadecimal digits)",
        ),
        EntryKind::ProjectVersion => (
            matches!(entry.subject.len(), 40 | 64) && hex(&entry.subject),
            "a full commit hash (40 or 64 lower-case hexadecimal digits)",
        ),
    };
    if ok {
        Ok(())
    } else {
        Err(DoiError::InvalidSubject {
            subject: entry.subject.clone(),
            expected,
        })
    }
}

fn stored_error(e: &DoiError) -> String {
    format!("{}: {e}", e.code())
}

fn after(now: DateTime<Utc>, d: Duration) -> DateTime<Utc> {
    TimeDelta::from_std(d)
        .ok()
        .and_then(|d| now.checked_add_signed(d))
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}
