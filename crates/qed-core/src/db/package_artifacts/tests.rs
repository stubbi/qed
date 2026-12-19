use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::Barrier;

use futures::{StreamExt, stream};

use super::*;
use crate::db::{roles::as_role, testdb};
use crate::package::artifacts::{
    ArtifactStream, ExactRead, Version,
    allocated::{AllocationPort, Allocations, WritePermit},
};

struct Provider {
    store: StoreId,
    bytes: Mutex<HashMap<AllocationVersion, Vec<u8>>>,
    read_gate: Option<(Arc<Barrier>, Arc<Barrier>)>,
}

impl Provider {
    fn new() -> Self {
        Self {
            store: StoreId::new("a".repeat(64)).unwrap(),
            bytes: Mutex::new(HashMap::new()),
            read_gate: None,
        }
    }
}

#[async_trait]
impl AllocationPort for Provider {
    fn store_id(&self) -> &StoreId {
        &self.store
    }

    async fn write_once(
        &self,
        permit: WritePermit,
        mut input: ArtifactStream,
    ) -> ArtifactResult<AllocationVersion> {
        let version = Version::new(
            self.store.clone(),
            permit.reservation().key().clone(),
            "actual-version".into(),
        )?;
        let mut bytes = Vec::new();
        while let Some(chunk) = input.next().await {
            bytes.extend(chunk?);
        }
        assert!(
            self.bytes
                .lock()
                .unwrap()
                .insert(version.clone(), bytes)
                .is_none()
        );
        Ok(version)
    }

    async fn read_exact(
        &self,
        version: &AllocationVersion,
    ) -> ArtifactResult<ExactRead<AllocationVersion>> {
        let bytes = self.bytes.lock().unwrap().get(version).cloned().unwrap();
        if let Some((arrived, release)) = &self.read_gate {
            arrived.wait().await;
            release.wait().await;
        }
        Ok(ExactRead {
            version: version.clone(),
            chunks: Box::pin(stream::iter([Ok(bytes)])),
        })
    }
}

fn input() -> ArtifactStream {
    Box::pin(stream::iter([Ok(b"Lean module".to_vec())]))
}

fn digest() -> ArtifactDigest {
    ArtifactDigest::new(crate::sha256_hex(b"Lean module"), 11).unwrap()
}

const TTL: Duration = Duration::from_secs(30);

#[tokio::test]
async fn concurrent_allocations_select_one_checked_exact_version_and_never_replace() {
    let Some(admin) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let pool = as_role(&admin, "qed_worker_access").await;
    let provider = Provider::new();
    let scope = Scope::Public;
    let db = PgAllocationRecords::new(pool, scope, provider.store.clone()).unwrap();
    let c = Allocations::new(&provider, &db, TTL).unwrap();
    assert_eq!(c.lookup(scope, digest()).await.unwrap(), None);

    let (a, b) = tokio::join!(
        db.acquire_writer(Uuid::new_v4(), TTL),
        db.acquire_writer(Uuid::new_v4(), TTL)
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    let (r1, r2) = tokio::join!(
        c.begin_upload(scope, a, digest(), input()),
        c.begin_upload(scope, b, digest(), input())
    );
    let (r1, r2) = (r1.unwrap(), r2.unwrap());
    assert_ne!(r1.version(), r2.version());
    assert_eq!(
        db.reserve_dispatch(r1.reservation()).await.unwrap_err(),
        ArtifactError::ReusedAllocation
    );
    let (v1, v2) = tokio::join!(c.verify_and_select(&r1), c.verify_and_select(&r2));
    let (v1, v2) = (v1.unwrap(), v2.unwrap());
    assert_eq!(v1, v2);
    assert_eq!(c.verify_and_select(&r1).await.unwrap(), v1);
    assert_eq!(c.lookup(scope, digest()).await.unwrap(), Some(v1));
    let wrong = ArtifactDigest::new(digest().sha256().into(), 12).unwrap();
    assert_eq!(
        c.lookup(scope, wrong).await.unwrap_err(),
        ArtifactError::RecordMismatch
    );
    for (table, expected) in [
        ("registry_artifact_allocations", 2),
        ("registry_artifact_receipts", 2),
        ("registry_artifact_byte_checks", 2),
        ("registry_artifact_selections", 1),
    ] {
        let actual: i64 = sqlx::query_scalar(&format!("select count(*) from {table}"))
            .fetch_one(&admin)
            .await
            .unwrap();
        assert_eq!(actual, expected, "{table}");
    }
    assert_eq!(
        sqlx::query("update registry_artifact_selections set version_id = 'changed'")
            .execute(&db.pool)
            .await
            .unwrap_err()
            .as_database_error()
            .unwrap()
            .code()
            .as_deref(),
        Some("42501")
    );
}

#[tokio::test]
async fn eight_writers_converge_on_one_selected_version() {
    let Some(admin) = testdb::pool().await else {
        return;
    };
    let pool = as_role(&admin, "qed_worker_access").await;
    let provider = Provider::new();
    let db = PgAllocationRecords::new(pool, Scope::Public, provider.store.clone()).unwrap();
    let c = Allocations::new(&provider, &db, TTL).unwrap();
    let writers =
        futures::future::join_all((0..8).map(|_| db.acquire_writer(Uuid::new_v4(), TTL))).await;
    let receipts = futures::future::join_all(
        writers
            .into_iter()
            .map(|w| c.begin_upload(Scope::Public, w.unwrap(), digest(), input())),
    )
    .await
    .into_iter()
    .collect::<ArtifactResult<Vec<_>>>()
    .unwrap();
    let winners = futures::future::join_all(receipts.iter().map(|r| c.verify_and_select(r)))
        .await
        .into_iter()
        .collect::<ArtifactResult<Vec<_>>>()
        .unwrap();
    assert_eq!(winners.len(), 8);
    assert!(winners.iter().all(|v| v == &winners[0]));
    let n: i64 = sqlx::query_scalar("select count(*) from registry_artifact_byte_checks")
        .fetch_one(&admin)
        .await
        .unwrap();
    assert_eq!(n, 8);
    assert_eq!(
        c.lookup(Scope::Public, digest()).await.unwrap(),
        Some(winners.into_iter().next().unwrap())
    );
}

#[tokio::test]
async fn scope_store_and_writer_are_bound_before_write_or_read() {
    let Some(admin) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let pool = as_role(&admin, "qed_worker_access").await;
    let provider = Provider::new();
    let mut owners = Vec::new();
    for name in ["one", "two"] {
        let id: Uuid = sqlx::query_scalar(
            "insert into identities (kind, display_name) values ('person', $1) returning id",
        )
        .bind(name)
        .fetch_one(&admin)
        .await
        .unwrap();
        owners.push(Scope::Owner { owner_id: id });
    }
    let [one, two] = owners.try_into().unwrap();
    let db1 = PgAllocationRecords::new(pool.clone(), one, provider.store.clone()).unwrap();
    let db2 = PgAllocationRecords::new(pool.clone(), two, provider.store.clone()).unwrap();
    let c1 = Allocations::new(&provider, &db1, TTL).unwrap();
    let c2 = Allocations::new(&provider, &db2, TTL).unwrap();
    let run = Uuid::new_v4();
    let lease = db1.acquire_writer(run, TTL).await.unwrap();
    assert_eq!(
        db2.acquire_writer(run, TTL).await.unwrap_err(),
        ArtifactError::FenceRejected
    );
    assert!(
        c2.begin_upload(two, lease, digest(), input())
            .await
            .is_err()
    );
    assert!(
        c1.begin_upload(two, lease, digest(), input())
            .await
            .is_err()
    );
    assert!(provider.bytes.lock().unwrap().is_empty());
    let r1 = c1
        .begin_upload(one, lease, digest(), input())
        .await
        .unwrap();
    let v1 = c1.verify_and_select(&r1).await.unwrap();
    assert!(c2.verify_and_select(&r1).await.is_err());
    assert!(c2.lookup(one, digest()).await.is_err());
    assert!(c2.lookup(two, digest()).await.unwrap().is_none());
    let lease2 = db2.acquire_writer(Uuid::new_v4(), TTL).await.unwrap();
    let reused = AllocationReservation::new(
        provider.store.clone(),
        AllocationKey::new(two, r1.version().key().generation(), digest()).unwrap(),
        lease2,
    );
    assert_eq!(
        db2.reserve_dispatch(&reused).await.unwrap_err(),
        ArtifactError::ReusedAllocation
    );
    let v2 = c2
        .verify_and_select(
            &c2.begin_upload(two, lease2, digest(), input())
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    assert_ne!(v1, v2);
    let wrong_store =
        PgAllocationRecords::new(pool, one, StoreId::new("b".repeat(64)).unwrap()).unwrap();
    let c = Allocations::new(&provider, &wrong_store, TTL).unwrap();
    assert_eq!(
        c.lookup(one, digest()).await.unwrap_err(),
        ArtifactError::RecordMismatch
    );
    assert!(c.begin_upload(one, lease, digest(), input()).await.is_err());
    let web = as_role(&admin, "qed_web_access").await;
    assert_eq!(
        sqlx::query("select * from registry_artifact_selections")
            .execute(&web)
            .await
            .unwrap_err()
            .as_database_error()
            .unwrap()
            .code()
            .as_deref(),
        Some("42501")
    );
}

#[tokio::test]
async fn expired_writer_cannot_dispatch_retain_or_select_and_new_fence_is_monotone() {
    let Some(admin) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let provider = Provider::new();
    let pool = as_role(&admin, "qed_worker_access").await;
    let scope = Scope::Public;
    let db = PgAllocationRecords::new(pool, scope, provider.store.clone()).unwrap();
    let c = Allocations::new(&provider, &db, TTL).unwrap();
    let run = Uuid::new_v4();
    let first = db
        .acquire_writer(run, Duration::from_secs(2))
        .await
        .unwrap();
    let r = c
        .begin_upload(scope, first, digest(), input())
        .await
        .unwrap();
    db.retain_receipt(&r).await.unwrap();
    assert_eq!(
        db.acquire_writer(run, TTL).await.unwrap_err(),
        ArtifactError::FenceRejected
    );
    sqlx::query("select pg_sleep(2.1)")
        .execute(&admin)
        .await
        .unwrap();
    assert_eq!(
        c.verify_and_select(&r).await.unwrap_err(),
        ArtifactError::FenceRejected
    );
    let second = db.acquire_writer(run, TTL).await.unwrap();
    assert_eq!(second.fence(), first.fence() + 1);
    assert_eq!(
        c.begin_upload(scope, first, digest(), input())
            .await
            .unwrap_err(),
        ArtifactError::FenceRejected
    );
    assert_eq!(
        c.verify_and_select(&r).await.unwrap_err(),
        ArtifactError::FenceRejected
    );
    let r2 = c
        .begin_upload(scope, second, digest(), input())
        .await
        .unwrap();
    assert_ne!(
        r2.version().key().generation(),
        r.version().key().generation()
    );
    assert_eq!(
        c.verify_and_select(&r2).await.unwrap().version(),
        r2.version()
    );
    assert_eq!(
        sqlx::query("update registry_artifact_writers set fence = fence - 1")
            .execute(&db.pool)
            .await
            .unwrap_err()
            .as_database_error()
            .unwrap()
            .code()
            .as_deref(),
        Some("23514")
    );
}

#[tokio::test]
async fn a_fence_advanced_during_readback_cannot_select() {
    let Some(admin) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let arrived = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let provider = Provider {
        read_gate: Some((arrived.clone(), release.clone())),
        ..Provider::new()
    };
    let scope = Scope::Public;
    let db = PgAllocationRecords::new(
        as_role(&admin, "qed_worker_access").await,
        scope,
        provider.store.clone(),
    )
    .unwrap();
    let c = Allocations::new(&provider, &db, TTL).unwrap();
    let run = Uuid::new_v4();
    let first = db
        .acquire_writer(run, Duration::from_secs(2))
        .await
        .unwrap();
    let receipt = c
        .begin_upload(scope, first, digest(), input())
        .await
        .unwrap();
    let (result, next) = tokio::join!(c.verify_and_select(&receipt), async {
        tokio::time::timeout(Duration::from_secs(10), arrived.wait())
            .await
            .unwrap();
        sqlx::query("select pg_sleep(2.1)")
            .execute(&admin)
            .await
            .unwrap();
        let next = db.acquire_writer(run, TTL).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), release.wait())
            .await
            .unwrap();
        next
    });
    assert!(matches!(result, Err(ArtifactError::FenceRejected)));
    assert_eq!(next.fence(), first.fence() + 1);
    let retained: i64 = sqlx::query_scalar("select count(*) from registry_artifact_receipts")
        .fetch_one(&admin)
        .await
        .unwrap();
    let selected: i64 = sqlx::query_scalar("select count(*) from registry_artifact_selections")
        .fetch_one(&admin)
        .await
        .unwrap();
    assert_eq!(retained, 1);
    assert_eq!(selected, 0);
}

#[tokio::test]
async fn composite_foreign_keys_reject_unchecked_or_mismatched_selection() {
    let Some(admin) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let provider = Provider::new();
    let scope = Scope::Public;
    let db = PgAllocationRecords::new(
        as_role(&admin, "qed_worker_access").await,
        scope,
        provider.store.clone(),
    )
    .unwrap();
    let c = Allocations::new(&provider, &db, TTL).unwrap();
    let writer = db.acquire_writer(Uuid::new_v4(), TTL).await.unwrap();
    let receipt = c
        .begin_upload(scope, writer, digest(), input())
        .await
        .unwrap();
    db.retain_receipt(&receipt).await.unwrap();
    let version = receipt.version();
    let before_check = sqlx::query(
        "insert into registry_artifact_selections
            (scope_id, sha256, bytes, store_id, generation, version_id)
         values ($1, $2, $3, $4, $5, $6)",
    )
    .bind(Uuid::nil())
    .bind(digest().sha256())
    .bind(digest().bytes() as i64)
    .bind(provider.store.digest())
    .bind(version.key().generation())
    .bind(version.version_id())
    .execute(&db.pool)
    .await
    .unwrap_err();
    assert_eq!(
        before_check.as_database_error().unwrap().code().as_deref(),
        Some("23503")
    );
    c.verify_and_select(&receipt).await.unwrap();
    // The owner can change a row only for maintenance; even it cannot point to different bytes.
    let wrong_version = sqlx::query("update registry_artifact_selections set version_id = 'wrong'")
        .execute(&admin)
        .await
        .unwrap_err();
    assert_eq!(
        wrong_version.as_database_error().unwrap().code().as_deref(),
        Some("23503")
    );
    let wrong_length = sqlx::query("update registry_artifact_selections set bytes = bytes + 1")
        .execute(&admin)
        .await
        .unwrap_err();
    assert_eq!(
        wrong_length.as_database_error().unwrap().code().as_deref(),
        Some("23503")
    );
}
