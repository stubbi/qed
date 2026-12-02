//! `PgDoiStore` against a real Postgres with every migration applied. Needs `DATABASE_URL`;
//! without it the tests print a note and pass.

mod support;

use std::sync::Arc;

use async_trait::async_trait;
use chrono::TimeDelta;
use qed_doi::{
    DoiError, DoiService, DoiState, DoiStore, EntryRecord, EntryRef, EntrySource, EntryStatus,
    Inserted, MemoryRegistrar, PgDoiStore, Scripted, ServiceConfig,
};
use sqlx::Row;
use support::*;

#[tokio::test]
async fn reserve_claim_and_mark() {
    let Some((pool, schema)) = database().await else {
        return;
    };
    let store = PgDoiStore::new(pool.clone());
    let entry = theorem_entry();

    let Inserted::Reserved(row) = store
        .insert_reserved(&entry, "10.82995/qed.2612.aaaaa", now())
        .await
        .unwrap()
    else {
        panic!("not inserted")
    };
    assert_eq!(
        (row.state, row.attempts, row.registered_at),
        (DoiState::Reserved, 0, None)
    );
    assert_eq!(row.entry, entry);

    let same_entry = store
        .insert_reserved(&entry, "10.82995/qed.2612.bbbbb", now())
        .await
        .unwrap();
    assert_eq!(same_entry, Inserted::EntryHasDoi(row.clone()));
    let taken = store
        .insert_reserved(&project_entry(), "10.82995/qed.2612.aaaaa", now())
        .await
        .unwrap();
    assert_eq!(taken, Inserted::DoiTaken);

    assert_eq!(
        store.by_doi("10.82995/QED.2612.AAAAA").await.unwrap(),
        Some(row.clone())
    );
    assert_eq!(store.by_entry(&project_entry()).await.unwrap(), None);

    let lease = now() + TimeDelta::minutes(10);
    let claimed = store.claim_due(now(), 10, lease).await.unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].lease_expires_at, Some(lease));
    assert!(
        store.claim_due(now(), 10, lease).await.unwrap().is_empty(),
        "leased"
    );

    let retry_at = now() + TimeDelta::minutes(1);
    store
        .mark_retry(row.id, now(), "datacite_unavailable: x", retry_at)
        .await
        .unwrap();
    let r = store.by_doi(&row.doi).await.unwrap().unwrap();
    assert_eq!(
        (r.attempts, r.next_attempt_at, r.lease_expires_at),
        (1, retry_at, None)
    );
    assert_eq!(r.last_error.as_deref(), Some("datacite_unavailable: x"));
    assert!(
        store.claim_due(now(), 10, lease).await.unwrap().is_empty(),
        "not due"
    );

    store
        .mark_failed(row.id, now(), "datacite_rejected: y")
        .await
        .unwrap();
    assert_eq!(
        store.by_doi(&row.doi).await.unwrap().unwrap().state,
        DoiState::Failed
    );
    store
        .mark_retry(row.id, now(), "ignored", retry_at)
        .await
        .unwrap();
    assert_eq!(
        store.by_doi(&row.doi).await.unwrap().unwrap().attempts,
        2,
        "failed rows stay"
    );

    let requeued = store.requeue_failed(row.id, now()).await.unwrap().unwrap();
    assert_eq!(
        (requeued.state, requeued.next_attempt_at),
        (DoiState::Reserved, now())
    );
    store.mark_registered(row.id, now()).await.unwrap();
    let done = store.by_doi(&row.doi).await.unwrap().unwrap();
    assert_eq!(
        (done.state, done.attempts, done.registered_at),
        (DoiState::Registered, 3, Some(now()))
    );
    assert_eq!(done.last_error, None);

    store.release(row.id, now(), retry_at).await.unwrap();
    store.mark_failed(row.id, now(), "ignored").await.unwrap();
    assert_eq!(
        store.by_doi(&row.doi).await.unwrap().unwrap(),
        done,
        "registered is final"
    );

    drop_schema(pool, &schema).await;
}

#[tokio::test]
async fn the_table_checks_its_own_invariants() {
    let Some((pool, schema)) = database().await else {
        return;
    };
    let upper = sqlx::query(
        "insert into dois (id, doi, entry_kind, entry_id, subject, next_attempt_at, reserved_at, updated_at) \
         values (gen_random_uuid(), '10.82995/QED.2612.AAAAA', 'theorem', gen_random_uuid(), 'x', now(), now(), now())",
    )
    .execute(&pool)
    .await;
    assert!(upper.is_err(), "DOIs are stored in lower case");
    let registered_without_date = sqlx::query(
        "insert into dois (id, doi, entry_kind, entry_id, subject, state, next_attempt_at, reserved_at, updated_at) \
         values (gen_random_uuid(), '10.82995/qed.2612.aaaaa', 'theorem', gen_random_uuid(), 'x', 'registered', now(), now(), now())",
    )
    .execute(&pool)
    .await;
    assert!(registered_without_date.is_err());

    let links: Vec<String> = sqlx::query(
        "select conname::text from pg_constraint \
         where contype = 'f' and (conrelid = 'dois'::regclass or confrelid = 'dois'::regclass)",
    )
    .fetch_all(&pool)
    .await
    .unwrap()
    .iter()
    .map(|r| r.get(0))
    .collect();
    assert!(links.is_empty(), "foreign keys on dois: {links:?}");
    let triggers: i64 = sqlx::query_scalar(
        "select count(*) from pg_trigger where tgrelid = 'dois'::regclass and not tgisinternal",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(triggers, 0);
    drop_schema(pool, &schema).await;
}

struct Fixed;

#[async_trait]
impl EntrySource for Fixed {
    async fn describe(&self, entry: &EntryRef) -> Result<Option<EntryRecord>, DoiError> {
        Ok(if entry == &theorem_entry() {
            Some(theorem_record())
        } else if entry == &project_entry() {
            Some(project_record())
        } else {
            None
        })
    }
}

#[tokio::test]
async fn the_service_on_postgres_retries_with_the_same_doi() {
    let Some((pool, schema)) = database().await else {
        return;
    };
    let store = Arc::new(PgDoiStore::new(pool.clone()));
    let registrar = Arc::new(MemoryRegistrar::new(PREFIX));
    let service = DoiService::new(store.clone(), registrar.clone(), ServiceConfig::default());

    let a = service
        .reserve(&theorem_entry(), EntryStatus::Verified, now())
        .await
        .unwrap();
    // Reserved a second later, so that the batch takes it second.
    let b = service
        .reserve(
            &project_entry(),
            EntryStatus::Verified,
            now() + TimeDelta::seconds(1),
        )
        .await
        .unwrap();
    assert_eq!(
        service
            .reserve(&theorem_entry(), EntryStatus::Verified, now())
            .await
            .unwrap()
            .doi,
        a.doi
    );

    registrar.script(Scripted::RegisterThenFail(DoiError::Unavailable {
        doi: a.doi.clone(),
        reason: "the request timed out".into(),
    }));
    let first = service
        .register_due(&Fixed, now() + TimeDelta::seconds(1))
        .await
        .unwrap();
    assert_eq!(first.registered, vec![b.doi.clone()]);
    assert_eq!(first.retrying.len(), 1);
    let second = service
        .register_due(&Fixed, now() + TimeDelta::minutes(2))
        .await
        .unwrap();
    assert_eq!(second.registered, vec![a.doi.clone()]);
    assert_eq!(registrar.len(), 2);
    assert_eq!(registrar.calls().iter().filter(|d| **d == a.doi).count(), 2);

    let count: i64 = sqlx::query_scalar("select count(*) from dois")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 2);
    drop_schema(pool, &schema).await;
}
