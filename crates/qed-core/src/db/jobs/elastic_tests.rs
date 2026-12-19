use super::*;
use std::collections::{BTreeMap, BTreeSet};

fn policy() -> ElasticClasses {
    ElasticClasses::new(&BTreeMap::from([
        ("S".into(), 1),
        ("M".into(), 6),
        ("L".into(), 1),
        ("XL".into(), 0),
    ]))
    .unwrap()
}
fn kinds() -> Vec<String> {
    ["verify", "sweep", "ingest", "publish"]
        .map(String::from)
        .to_vec()
}

async fn add(pool: &PgPool, class: &str, kind: &str, priority: i32) -> Uuid {
    let mut job = NewJob::new(kind, serde_json::json!({}));
    job.cost_class = class;
    job.priority = priority;
    enqueue(pool, job).await.unwrap()
}

#[tokio::test]
async fn elastic_small_requests_fill_only_the_configured_global_verify_budget() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    for client_count in [1usize, 2, 4] {
        // At most eight fresh requests across simulated clients, plus two queued
        // controls to show the total cap. Each client has its own request keys.
        let mut clients = tokio::task::JoinSet::new();
        for client in 0..client_count {
            let pool = pool.clone();
            clients.spawn(async move {
                for request in 0..8 / client_count {
                    let mut job = NewJob::new(
                        "verify",
                        serde_json::json!({
                            "client": client, "request": request,
                        }),
                    );
                    job.cost_class = "S";
                    job.idempotency_key =
                        Some(format!("elastic:{client_count}:{client}:{request}"));
                    enqueue(&pool, job).await.unwrap();
                }
            });
        }
        while let Some(result) = clients.join_next().await {
            result.unwrap();
        }
        for _ in 0..2 {
            add(&pool, "S", "verify", 100).await;
        }
        add(&pool, "XL", "verify", 0).await;

        let mut claimers = tokio::task::JoinSet::new();
        for worker in 0..12 {
            let pool = pool.clone();
            claimers.spawn(async move {
                claim_elastic(
                    &pool,
                    &format!("worker-{worker}"),
                    &kinds(),
                    &policy(),
                    60,
                    None,
                )
                .await
                .unwrap()
            });
        }
        let mut ids = BTreeSet::new();
        let mut borrowed = 0;
        while let Some(result) = claimers.join_next().await {
            if let Some(claim) = result.unwrap() {
                assert!(ids.insert(claim.job.id));
                assert_eq!(claim.job.attempts, 1);
                borrowed += usize::from(claim.borrowed);
            }
        }
        assert_eq!(ids.len(), 8, "{client_count} clients");
        assert_eq!(borrowed, 7, "{client_count} clients");
        assert_eq!(policy().borrowed_slots(&pool).await.unwrap(), 7);
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "select cost_class, count(*) from jobs where state='running' group by cost_class",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows, [("S".into(), 8)]);
        sqlx::query("delete from jobs")
            .execute(&pool)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn elastic_reserved_work_reclaims_the_next_slot_and_parking_is_exact() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let policy = policy();
    let kinds = kinds();
    for _ in 0..12 {
        add(&pool, "S", "verify", 0).await;
    }
    let parked = add(&pool, "XL", "verify", -10).await;
    let mut first = Vec::new();
    for _ in 0..8 {
        first.push(
            claim_elastic(&pool, "small", &kinds, &policy, 60, Some(8))
                .await
                .unwrap()
                .unwrap(),
        );
    }
    let medium = add(&pool, "M", "verify", 999).await;
    let large = add(&pool, "L", "verify", 999).await;
    assert!(
        claim_elastic(&pool, "next", &kinds, &policy, 60, Some(8))
            .await
            .unwrap()
            .is_none()
    );
    assert!(complete(&pool, first[0].job.id, "small").await.unwrap());
    let next = claim_elastic(&pool, "next", &kinds, &policy, 60, Some(8))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        next.job.id, medium,
        "older reserved work precedes every borrowed small job"
    );
    assert!(!next.borrowed);
    assert!(complete(&pool, first[1].job.id, "small").await.unwrap());
    let next = claim_elastic(&pool, "next", &kinds, &policy, 60, Some(8))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.job.id, large);
    assert!(!next.borrowed);
    assert!(
        claim_elastic(&pool, "next", &kinds, &policy, 60, Some(3))
            .await
            .unwrap()
            .is_none(),
        "shrinking room cannot create new verify leases"
    );
    let sweep = add(&pool, "M", "sweep", 10).await;
    let next = claim_elastic(&pool, "other", &kinds, &policy, 60, Some(0))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        next.job.id, sweep,
        "room only gates verify, not other work in its reserved class"
    );
    assert!(!next.borrowed);
    assert!(
        claim_elastic(&pool, "next", &kinds, &policy, 60, Some(0))
            .await
            .unwrap()
            .is_none()
    );
    let state: String = sqlx::query_scalar("select state from jobs where id=$1")
        .bind(parked)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(state, "queued");
}

#[tokio::test]
async fn elastic_never_borrows_for_larger_or_other_job_kinds_and_fences_lease_release() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let policy = ElasticClasses::new(&BTreeMap::from([
        ("S".into(), 1),
        ("M".into(), 1),
        ("L".into(), 1),
    ]))
    .unwrap();
    let kinds = kinds();
    let medium = add(&pool, "M", "verify", 0).await;
    add(&pool, "M", "verify", 0).await;
    let sweep = add(&pool, "S", "sweep", 0).await;
    add(&pool, "S", "sweep", 0).await;
    let a = claim_elastic(&pool, "old", &kinds, &policy, 60, None)
        .await
        .unwrap()
        .unwrap();
    let b = claim_elastic(&pool, "old", &kinds, &policy, 60, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!([a.job.id, b.job.id], [medium, sweep]);
    assert!(
        claim_elastic(&pool, "new", &kinds, &policy, 60, None)
            .await
            .unwrap()
            .is_none()
    );
    let small = add(&pool, "S", "verify", 100).await;
    let c = claim_elastic(&pool, "old", &kinds, &policy, 60, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(c.job.id, small);
    assert!(c.borrowed);
    sqlx::query("update jobs set lease_expires_at = now()-interval '1 second' where id=$1")
        .bind(small)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        claim_elastic(&pool, "new", &kinds, &policy, 60, Some(2))
            .await
            .unwrap()
            .is_none(),
        "expired leases count until released"
    );
    assert_eq!(release_expired(&pool, false).await.unwrap(), 1);
    sqlx::query("update jobs set run_after=now() where id=$1")
        .bind(small)
        .execute(&pool)
        .await
        .unwrap();
    let retry = claim_elastic(&pool, "new", &kinds, &policy, 60, Some(2))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(retry.job.id, small);
    assert_eq!(
        retry.job.attempts, 1,
        "a lease that ran out is an interruption and used no attempt"
    );
    assert!(!heartbeat(&pool, small, "old", None, 60).await.unwrap());
    assert!(!complete(&pool, small, "old").await.unwrap());
    assert!(complete(&pool, small, "new").await.unwrap());
}

#[tokio::test]
async fn elastic_equal_timestamp_reserved_claims_are_ordered_by_id() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let policy = policy();
    let kinds = kinds();
    let mut ids = Vec::new();
    for class in ["L", "M", "S"] {
        ids.push(add(&pool, class, "verify", 100).await);
    }
    sqlx::query("update jobs set run_after = now()-interval '1 second'")
        .execute(&pool)
        .await
        .unwrap();
    ids.sort();
    for id in ids {
        let next = claim_elastic(&pool, "w", &kinds, &policy, 60, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next.job.id, id);
        assert!(!next.borrowed);
    }
}

#[tokio::test]
async fn elastic_room_of_one_preserves_class_fairness_and_per_class_priority() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let policy = policy();
    let kinds = kinds();
    let older_medium = add(&pool, "M", "verify", 999).await;
    sqlx::query("update jobs set run_after=now()-interval '1 minute' where id=$1")
        .bind(older_medium)
        .execute(&pool)
        .await
        .unwrap();
    add(&pool, "S", "verify", 0).await;
    let next = claim_elastic(&pool, "w", &kinds, &policy, 60, Some(1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        next.job.id, older_medium,
        "new high-priority work of another class cannot endlessly defer an older reservation"
    );
    assert!(complete(&pool, next.job.id, "w").await.unwrap());
    let low = add(&pool, "M", "verify", 900).await;
    sqlx::query("update jobs set run_after=now()-interval '1 hour' where id=$1")
        .bind(low)
        .execute(&pool)
        .await
        .unwrap();
    let high = add(&pool, "M", "verify", 1).await;
    sqlx::query("update jobs set run_after=now()-interval '2 minutes' where id=$1")
        .bind(high)
        .execute(&pool)
        .await
        .unwrap();
    let next = claim_elastic(&pool, "w", &kinds, &policy, 60, Some(1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        next.job.id, high,
        "priority within one cost class is unchanged"
    );
}

#[tokio::test]
async fn elastic_lease_starts_after_waiting_for_the_claim_lock() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let id = add(&pool, "S", "verify", 100).await;
    let mut hold = pool.begin().await.unwrap();
    lock_claim(&mut hold).await.unwrap();
    let other = pool.clone();
    let pending = tokio::spawn(async move {
        claim_elastic(&other, "w", &kinds(), &policy(), 1, None)
            .await
            .unwrap()
            .unwrap()
    });
    tokio::time::sleep(std::time::Duration::from_millis(1300)).await;
    assert!(!pending.is_finished());
    hold.commit().await.unwrap();
    assert_eq!(pending.await.unwrap().job.id, id);
    let original_lease_age: bool =
        sqlx::query_scalar("select lease_expires_at > clock_timestamp() from jobs where id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        original_lease_age,
        "lease must begin when claimed, not when waiting for the lock"
    );
}

/// A job that takes up a suspended run goes first, but only within the room budget: it runs a
/// verification as any other does (ADR 0053).
#[tokio::test]
async fn elastic_resume_claims_wait_for_the_room_budget() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let busy = add(&pool, "M", "verify", 0).await;
    let first = claim_elastic(&pool, "w1", &kinds(), &policy(), 60, Some(1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.job.id, busy);
    let resumes = add(&pool, "M", "verify", 0).await;
    sqlx::query("update jobs set resume_run = gen_random_uuid() where id = $1")
        .bind(resumes)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        claim_elastic(&pool, "w2", &kinds(), &policy(), 60, Some(1))
            .await
            .unwrap()
            .is_none(),
        "the room is used"
    );
    let next = claim_elastic(&pool, "w2", &kinds(), &policy(), 60, Some(2))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.job.id, resumes);
    assert!(next.job.resume_run.is_some() && next.job.locked_at.is_some());
}
