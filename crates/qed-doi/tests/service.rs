//! Reservation and batched registration against the in-memory store and registrar.

mod support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use qed_doi::{
    DoiError, DoiRow, DoiService, DoiState, DoiStore, EntryRecord, EntryRef, EntrySource,
    EntryStatus, Inserted, MemoryDoiStore, MemoryRegistrar, Scripted, ServiceConfig,
};
use support::*;
use uuid::Uuid;

#[derive(Default)]
struct Source {
    records: Mutex<HashMap<EntryRef, EntryRecord>>,
}

impl Source {
    fn with(entries: &[(EntryRef, EntryRecord)]) -> Source {
        Source {
            records: Mutex::new(entries.iter().cloned().collect()),
        }
    }

    fn set_status(&self, entry: &EntryRef, status: EntryStatus) {
        self.records.lock().unwrap().get_mut(entry).unwrap().status = status;
    }
}

#[async_trait]
impl EntrySource for Source {
    async fn describe(&self, entry: &EntryRef) -> Result<Option<EntryRecord>, DoiError> {
        Ok(self.records.lock().unwrap().get(entry).cloned())
    }
}

fn unavailable() -> DoiError {
    DoiError::Unavailable {
        doi: "x".into(),
        reason: "the request timed out".into(),
    }
}

fn setup(config: ServiceConfig) -> (Arc<MemoryDoiStore>, Arc<MemoryRegistrar>, DoiService) {
    let store = Arc::new(MemoryDoiStore::new());
    let registrar = Arc::new(MemoryRegistrar::new(PREFIX));
    let service = DoiService::new(store.clone(), registrar.clone(), config);
    (store, registrar, service)
}

fn later(minutes: i64) -> DateTime<Utc> {
    now() + TimeDelta::minutes(minutes)
}

fn other_theorem(n: u8) -> (EntryRef, EntryRecord) {
    let mut entry = theorem_entry();
    entry.id = Uuid::from_bytes([n; 16]);
    let mut record = theorem_record();
    record.name = format!("Nat.lemma_{n}");
    (entry, record)
}

#[tokio::test]
async fn reserve_gives_one_doi_per_entry_and_subject() {
    let (store, _, service) = setup(ServiceConfig::default());
    let first = service
        .reserve(&theorem_entry(), EntryStatus::Verified, now())
        .await
        .unwrap();
    let again = service
        .reserve(&theorem_entry(), EntryStatus::Conditional, later(5))
        .await
        .unwrap();
    assert_eq!(first.doi, again.doi);
    assert!(first.doi.starts_with("10.82995/qed.2612."), "{}", first.doi);
    assert!(qed_doi::is_doi(&first.doi));
    assert_eq!(first.state, DoiState::Reserved);

    let mut changed = theorem_entry();
    changed.subject = "a".repeat(64);
    let new_statement = service
        .reserve(&changed, EntryStatus::Verified, now())
        .await
        .unwrap();
    assert_ne!(
        new_statement.doi, first.doi,
        "a changed statement is a new entry"
    );
    assert_eq!(store.all().len(), 2);
}

#[tokio::test]
async fn reserve_refuses_unverified_entries_and_bad_subjects() {
    let (store, _, service) = setup(ServiceConfig::default());
    for status in [
        EntryStatus::Failed,
        EntryStatus::Pending,
        EntryStatus::Incomplete,
    ] {
        let err = service
            .reserve(&theorem_entry(), status, now())
            .await
            .unwrap_err();
        assert_eq!(err.code(), "not_verified");
    }
    let mut entry = theorem_entry();
    entry.subject = "ABC".into();
    let err = service
        .reserve(&entry, EntryStatus::Verified, now())
        .await
        .unwrap_err();
    assert_eq!(err.code(), "invalid_subject");
    let mut entry = project_entry();
    entry.subject = "main".into();
    assert!(
        service
            .reserve(&entry, EntryStatus::Verified, now())
            .await
            .is_err()
    );
    assert!(store.all().is_empty());
}

/// A store whose first `taken` inserts collide with another entry's DOI.
struct Crowded {
    inner: MemoryDoiStore,
    taken: Mutex<u32>,
    draws: Mutex<Vec<String>>,
}

#[async_trait]
impl DoiStore for Crowded {
    async fn by_entry(&self, entry: &EntryRef) -> Result<Option<DoiRow>, DoiError> {
        self.inner.by_entry(entry).await
    }
    async fn by_doi(&self, doi: &str) -> Result<Option<DoiRow>, DoiError> {
        self.inner.by_doi(doi).await
    }
    async fn insert_reserved(
        &self,
        entry: &EntryRef,
        doi: &str,
        now: DateTime<Utc>,
    ) -> Result<Inserted, DoiError> {
        self.draws.lock().unwrap().push(doi.to_string());
        {
            let mut taken = self.taken.lock().unwrap();
            if *taken > 0 {
                *taken -= 1;
                return Ok(Inserted::DoiTaken);
            }
        }
        self.inner.insert_reserved(entry, doi, now).await
    }
    async fn requeue_failed(
        &self,
        id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<Option<DoiRow>, DoiError> {
        self.inner.requeue_failed(id, now).await
    }
    async fn claim_due(
        &self,
        now: DateTime<Utc>,
        limit: u32,
        lease_until: DateTime<Utc>,
    ) -> Result<Vec<DoiRow>, DoiError> {
        self.inner.claim_due(now, limit, lease_until).await
    }
    async fn mark_registered(&self, id: Uuid, now: DateTime<Utc>) -> Result<(), DoiError> {
        self.inner.mark_registered(id, now).await
    }
    async fn mark_retry(
        &self,
        id: Uuid,
        now: DateTime<Utc>,
        error: &str,
        retry_at: DateTime<Utc>,
    ) -> Result<(), DoiError> {
        self.inner.mark_retry(id, now, error, retry_at).await
    }
    async fn mark_failed(&self, id: Uuid, now: DateTime<Utc>, error: &str) -> Result<(), DoiError> {
        self.inner.mark_failed(id, now, error).await
    }
    async fn release(
        &self,
        id: Uuid,
        now: DateTime<Utc>,
        not_before: DateTime<Utc>,
    ) -> Result<(), DoiError> {
        self.inner.release(id, now, not_before).await
    }
}

#[tokio::test]
async fn a_taken_suffix_is_drawn_again_before_anything_is_registered() {
    let store = Arc::new(Crowded {
        inner: MemoryDoiStore::new(),
        taken: Mutex::new(2),
        draws: Mutex::default(),
    });
    let registrar = Arc::new(MemoryRegistrar::new(PREFIX));
    let service = DoiService::new(store.clone(), registrar.clone(), ServiceConfig::default());
    let row = service
        .reserve(&theorem_entry(), EntryStatus::Verified, now())
        .await
        .unwrap();
    let draws = store.draws.lock().unwrap().clone();
    assert_eq!(draws.len(), 3);
    assert_eq!(draws[2], row.doi);
    assert!(registrar.calls().is_empty());

    *store.taken.lock().unwrap() = u32::MAX;
    let (entry, _) = other_theorem(7);
    let err = service
        .reserve(&entry, EntryStatus::Verified, now())
        .await
        .unwrap_err();
    assert_eq!(err.code(), "suffix_space_crowded");
}

#[tokio::test]
async fn a_batch_registers_what_is_due() {
    let (store, registrar, service) = setup(ServiceConfig::default());
    let source = Source::with(&[
        (theorem_entry(), theorem_record()),
        (project_entry(), project_record()),
    ]);
    let a = service
        .reserve(&theorem_entry(), EntryStatus::Verified, now())
        .await
        .unwrap();
    let b = service
        .reserve(&project_entry(), EntryStatus::Verified, now())
        .await
        .unwrap();
    let report = service.register_due(&source, now()).await.unwrap();
    assert_eq!(report.claimed, 2);
    assert_eq!(report.registered, vec![a.doi.clone(), b.doi.clone()]);
    assert!(report.failed.is_empty() && report.retrying.is_empty());
    let stored = registrar.get(&a.doi).unwrap();
    assert_eq!(stored.url, format!("https://qedsquare.com/doi/{}", a.doi));
    for row in store.all() {
        assert_eq!(row.state, DoiState::Registered);
        assert_eq!(row.attempts, 1);
        assert_eq!(row.registered_at, Some(now()));
    }
    let again = service.register_due(&source, later(1)).await.unwrap();
    assert_eq!(again.claimed, 0, "registered DOIs are not sent again");
}

#[tokio::test]
async fn an_uncertain_registration_is_retried_with_the_same_doi() {
    let (store, registrar, service) = setup(ServiceConfig::default());
    let source = Source::with(&[(theorem_entry(), theorem_record())]);
    let row = service
        .reserve(&theorem_entry(), EntryStatus::Verified, now())
        .await
        .unwrap();

    // DataCite registered the DOI, but the answer never arrived.
    registrar.script(Scripted::RegisterThenFail(unavailable()));
    let first = service.register_due(&source, now()).await.unwrap();
    assert_eq!(first.retrying.len(), 1);
    assert_eq!(first.retrying[0].1.code, "datacite_unavailable");
    let waiting = store.all().remove(0);
    assert_eq!(waiting.state, DoiState::Reserved);
    assert_eq!(waiting.attempts, 1);
    assert_eq!(
        waiting.next_attempt_at,
        later(1),
        "backoff_base after one attempt"
    );
    assert!(
        waiting
            .last_error
            .as_deref()
            .unwrap()
            .starts_with("datacite_unavailable: ")
    );

    assert_eq!(
        service.register_due(&source, now()).await.unwrap().claimed,
        0,
        "not due yet"
    );
    let second = service.register_due(&source, later(1)).await.unwrap();
    assert_eq!(second.registered, vec![row.doi.clone()]);

    assert_eq!(registrar.calls(), vec![row.doi.clone(), row.doi.clone()]);
    assert_eq!(registrar.len(), 1, "one DOI at the registrar");
    assert_eq!(store.all().len(), 1, "no second suffix");
    assert_eq!(
        service
            .reserve(&theorem_entry(), EntryStatus::Verified, later(2))
            .await
            .unwrap()
            .doi,
        row.doi
    );
}

#[tokio::test]
async fn too_many_attempts_fail_and_reserve_queues_the_same_doi_again() {
    let config = ServiceConfig {
        max_attempts: 2,
        ..ServiceConfig::default()
    };
    let (store, registrar, service) = setup(config);
    let source = Source::with(&[(theorem_entry(), theorem_record())]);
    let row = service
        .reserve(&theorem_entry(), EntryStatus::Verified, now())
        .await
        .unwrap();
    registrar.script(Scripted::Fail(unavailable()));
    registrar.script(Scripted::Fail(unavailable()));
    service.register_due(&source, now()).await.unwrap();
    let report = service.register_due(&source, later(60)).await.unwrap();
    assert_eq!(report.failed.len(), 1);
    let failed = store.all().remove(0);
    assert_eq!((failed.state, failed.attempts), (DoiState::Failed, 2));
    assert_eq!(
        service
            .register_due(&source, later(600))
            .await
            .unwrap()
            .claimed,
        0
    );

    let requeued = service
        .reserve(&theorem_entry(), EntryStatus::Verified, later(600))
        .await
        .unwrap();
    assert_eq!(
        (requeued.doi.as_str(), requeued.state),
        (row.doi.as_str(), DoiState::Reserved)
    );
    let report = service.register_due(&source, later(600)).await.unwrap();
    assert_eq!(report.registered, vec![row.doi]);
}

#[tokio::test]
async fn a_rejection_fails_at_once_with_datacites_reasons() {
    let (store, registrar, service) = setup(ServiceConfig::default());
    let source = Source::with(&[(theorem_entry(), theorem_record())]);
    service
        .reserve(&theorem_entry(), EntryStatus::Verified, now())
        .await
        .unwrap();
    registrar.script(Scripted::Fail(DoiError::Rejected {
        doi: "x".into(),
        status: 422,
        details: vec!["url Is not allowed by repository domain settings".into()],
    }));
    let report = service.register_due(&source, now()).await.unwrap();
    assert_eq!(report.failed[0].1.code, "datacite_rejected");
    assert!(report.failed[0].1.message.contains("domain settings"));
    assert_eq!(store.all()[0].state, DoiState::Failed);
}

#[tokio::test]
async fn rate_limiting_pauses_the_batch_without_counting_attempts() {
    let (store, registrar, service) = setup(ServiceConfig::default());
    let entries: Vec<_> = (1..=3).map(other_theorem).collect();
    let source = Source::with(&entries);
    for (entry, _) in &entries {
        service
            .reserve(entry, EntryStatus::Verified, now())
            .await
            .unwrap();
    }
    registrar.script(Scripted::Fail(DoiError::RateLimited {
        retry_after: Some(Duration::from_secs(120)),
    }));
    let report = service.register_due(&source, now()).await.unwrap();
    assert_eq!(report.claimed, 3);
    assert_eq!(
        report.stopped.as_ref().unwrap().code,
        "datacite_rate_limited"
    );
    assert_eq!(registrar.calls().len(), 1, "stopped after the first answer");
    for row in store.all() {
        assert_eq!((row.state, row.attempts), (DoiState::Reserved, 0));
        assert_eq!(row.next_attempt_at, later(2));
        assert_eq!(row.lease_expires_at, None);
    }
    let resumed = service.register_due(&source, later(2)).await.unwrap();
    assert_eq!(resumed.registered.len(), 3);
}

#[tokio::test]
async fn refused_credentials_stop_the_batch_and_change_nothing() {
    let (store, registrar, service) = setup(ServiceConfig::default());
    let entries: Vec<_> = (1..=2).map(other_theorem).collect();
    let source = Source::with(&entries);
    for (entry, _) in &entries {
        service
            .reserve(entry, EntryStatus::Verified, now())
            .await
            .unwrap();
    }
    registrar.script(Scripted::Fail(DoiError::Unauthorized { status: 401 }));
    let err = service.register_due(&source, now()).await.unwrap_err();
    assert_eq!(err.code(), "datacite_unauthorized");
    assert!(err.next_step().contains("qed-datacite"));
    for row in store.all() {
        assert_eq!(
            (row.state, row.attempts, row.lease_expires_at),
            (DoiState::Reserved, 0, None)
        );
    }
}

#[tokio::test]
async fn an_entry_that_is_no_longer_verified_is_never_sent() {
    let (store, registrar, service) = setup(ServiceConfig::default());
    let source = Source::with(&[
        (theorem_entry(), theorem_record()),
        (project_entry(), project_record()),
    ]);
    service
        .reserve(&theorem_entry(), EntryStatus::Verified, now())
        .await
        .unwrap();
    service
        .reserve(&project_entry(), EntryStatus::Verified, now())
        .await
        .unwrap();
    source.set_status(&theorem_entry(), EntryStatus::Failed);
    source.records.lock().unwrap().remove(&project_entry());
    let report = service.register_due(&source, now()).await.unwrap();
    let codes: Vec<&str> = report.failed.iter().map(|(_, e)| e.code).collect();
    assert_eq!(codes, ["not_verified", "entry_missing"]);
    assert!(registrar.calls().is_empty());
    assert!(store.all().iter().all(|r| r.state == DoiState::Failed));
}

#[tokio::test]
async fn batches_respect_their_size_and_leases() {
    let config = ServiceConfig {
        batch_size: 2,
        ..ServiceConfig::default()
    };
    let (store, _, service) = setup(config);
    let entries: Vec<_> = (1..=3).map(other_theorem).collect();
    let source = Source::with(&entries);
    for (entry, _) in &entries {
        service
            .reserve(entry, EntryStatus::Verified, now())
            .await
            .unwrap();
    }
    let claimed = store.claim_due(now(), 2, later(10)).await.unwrap();
    assert_eq!(claimed.len(), 2);
    let report = service.register_due(&source, now()).await.unwrap();
    assert_eq!(report.claimed, 1, "two rows are leased by another worker");
    let report = service.register_due(&source, later(11)).await.unwrap();
    assert_eq!(report.claimed, 2, "expired leases are claimed again");
}
