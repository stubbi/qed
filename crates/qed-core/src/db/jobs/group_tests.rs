use serde_json::json;

use super::*;
use crate::db::jobs::{claim_within, complete, retry_fault};

/// An account that sends verification batches.
async fn account(pool: &PgPool, handle: &str) -> Uuid {
    let owner: Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', $1, $1) returning id",
    )
    .bind(handle)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into verification_clients (owner_id, environments, items_per_hour, in_flight, bytes_per_hour, enabled)
         values ($1, array['e1', 'e2'], 1000, 1000, 1000000, true)",
    )
    .bind(owner)
    .execute(pool)
    .await
    .unwrap();
    owner
}

/// One batch item of `owner`: a private candidate in `environment` with its verify job.
async fn item(pool: &PgPool, owner: Uuid, environment: &str, style: &str) -> Uuid {
    sqlx::query(
        "insert into sources (id, name, kind) values ('verification-requests', 'r', 'submissions')
         on conflict (id) do nothing",
    )
    .execute(pool)
    .await
    .unwrap();
    let batch: Uuid = sqlx::query_scalar(
        "insert into verification_batches (owner_id, request_id, request_sha256, item_count, body_bytes)
         values ($1, gen_random_uuid(), repeat('0', 64), 1, 1) returning id",
    )
    .bind(owner)
    .fetch_one(pool)
    .await
    .unwrap();
    let candidate: Uuid = sqlx::query_scalar(
        "insert into candidates (source_id, external_id, kind, owner_id, payload, state, visibility)
         values ('verification-requests', gen_random_uuid()::text, 'pair', $1, $2, 'queued', 'private')
         returning id",
    )
    .bind(owner)
    .bind(json!({"environment": environment, "spec": {"kind": "pair", "style": style}}))
    .fetch_one(pool)
    .await
    .unwrap();
    let job: Uuid = sqlx::query_scalar(
        "insert into jobs (kind, payload, cost_class, priority) values ('verify', $1, 'M', 120)
         returning id",
    )
    .bind(json!({"candidate": candidate, "via": "verification-batch"}))
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into verification_batch_items (batch_id, ordinal, client_key, candidate_id, job_id)
         values ($1, 0, 'k', $2, $3)",
    )
    .bind(batch)
    .bind(candidate)
    .bind(job)
    .execute(pool)
    .await
    .unwrap();
    job
}

fn verify() -> Vec<String> {
    vec!["verify".to_string()]
}

fn m() -> Vec<String> {
    vec!["M".to_string()]
}

async fn group_of(pool: &PgPool, job: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("select run_group from jobs where id = $1")
        .bind(job)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Only first attempts of one account's private statement pairs in the lead's environment and
/// class join its group, up to the limit, oldest first.
#[tokio::test]
async fn a_group_takes_only_one_accounts_first_attempts_in_one_environment() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let (a, b) = (account(&pool, "a").await, account(&pool, "b").await);
    let lead = item(&pool, a, "e1", "statement").await;
    let same = [
        item(&pool, a, "e1", "statement").await,
        item(&pool, a, "e1", "statement").await,
        item(&pool, a, "e1", "statement").await,
    ];
    let others = [
        item(&pool, a, "e2", "statement").await,
        item(&pool, b, "e1", "statement").await,
        item(&pool, a, "e1", "same_name").await,
    ];
    sqlx::query("update jobs set attempts = 1, run_after = now() where id = $1")
        .bind(same[0])
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("update jobs set priority = 0 where id <> $1")
        .bind(lead)
        .execute(&pool)
        .await
        .unwrap();
    // The lead is claimed as any job is.
    sqlx::query("update jobs set priority = -1 where id = $1")
        .bind(lead)
        .execute(&pool)
        .await
        .unwrap();
    let claimed = claim_within(&pool, "w", &verify(), &m(), 60, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, lead);
    let key = group_key(&pool, "w", &claimed).await.unwrap().unwrap();
    assert_eq!(
        key,
        GroupKey {
            owner: a,
            environment: "e1".into(),
            cost_class: "M".into()
        }
    );
    let group = Uuid::new_v4();
    let followers = claim_group(&pool, "w", lead, &key, group, 5, 60)
        .await
        .unwrap();
    let mut got: Vec<Uuid> = followers.iter().map(|j| j.id).collect();
    got.sort();
    let mut want = vec![same[1], same[2]];
    want.sort();
    assert_eq!(got, want, "a second attempt and other keys stay out");
    assert!(followers.iter().all(|j| j.attempts == 1));
    for job in [lead, same[1], same[2]] {
        assert_eq!(group_of(&pool, job).await, Some(group));
    }
    for job in [same[0], others[0], others[1], others[2]] {
        let state: String = sqlx::query_scalar("select state from jobs where id = $1")
            .bind(job)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(state, "queued");
        assert_eq!(group_of(&pool, job).await, None);
    }
    let none = claim_group(&pool, "w", lead, &key, group, 5, 60)
        .await
        .unwrap();
    assert!(none.is_empty(), "no member is claimed twice");
}

#[tokio::test]
async fn a_group_takes_no_more_than_its_limit() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let a = account(&pool, "a").await;
    for _ in 0..6 {
        item(&pool, a, "e1", "statement").await;
    }
    let lead = claim_within(&pool, "w", &verify(), &m(), 60, None)
        .await
        .unwrap()
        .unwrap();
    let key = group_key(&pool, "w", &lead).await.unwrap().unwrap();
    let followers = claim_group(&pool, "w", lead.id, &key, Uuid::new_v4(), 3, 60)
        .await
        .unwrap();
    assert_eq!(followers.len(), 3);
    let queued: i64 = sqlx::query_scalar("select count(*) from jobs where state = 'queued'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(queued, 2);
}

/// A job that is not a batch item, is on a later attempt, or that another worker holds leads
/// no group.
#[tokio::test]
async fn only_a_held_first_attempt_of_a_batch_item_leads_a_group() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let a = account(&pool, "a").await;
    let job = item(&pool, a, "e1", "statement").await;
    let lead = claim_within(&pool, "w", &verify(), &m(), 60, None)
        .await
        .unwrap()
        .unwrap();
    assert!(group_key(&pool, "other", &lead).await.unwrap().is_none());
    assert!(retry_fault(&pool, job, "w", "fault").await.unwrap());
    sqlx::query("update jobs set run_after = now() where id = $1")
        .bind(job)
        .execute(&pool)
        .await
        .unwrap();
    let again = claim_within(&pool, "w", &verify(), &m(), 60, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((again.id, again.attempts), (job, 2));
    assert!(group_key(&pool, "w", &again).await.unwrap().is_none());

    sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
        .execute(&pool)
        .await
        .unwrap();
    let sweep = crate::db::jobs::enqueue(
        &pool,
        crate::db::jobs::NewJob::new("verify", json!({"candidate": Uuid::new_v4()})),
    )
    .await
    .unwrap();
    let claimed = claim_within(&pool, "w", &verify(), &m(), 60, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, sweep);
    assert!(group_key(&pool, "w", &claimed).await.unwrap().is_none());
}

/// A group run holds one run's room: its members count once against the budget, and the
/// reaper and the room see its volume as a running run's.
#[tokio::test]
async fn a_group_counts_as_one_run() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let a = account(&pool, "a").await;
    for _ in 0..5 {
        item(&pool, a, "e1", "statement").await;
    }
    let lead = claim_within(&pool, "w", &verify(), &m(), 60, Some(2))
        .await
        .unwrap()
        .unwrap();
    let key = group_key(&pool, "w", &lead).await.unwrap().unwrap();
    let group = Uuid::new_v4();
    let followers = claim_group(&pool, "w", lead.id, &key, group, 2, 60)
        .await
        .unwrap();
    assert_eq!(followers.len(), 2);
    let alone = claim_within(&pool, "w", &verify(), &m(), 60, Some(2))
        .await
        .unwrap();
    assert!(alone.is_some(), "three members of one group are one run");
    assert!(
        claim_within(&pool, "w", &verify(), &m(), 60, Some(2))
            .await
            .unwrap()
            .is_none(),
        "the group and one run fill a budget of two"
    );
    let running: Vec<String> = sqlx::query_scalar(crate::db::runs::RUNNING_SQL)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(running.contains(&group.to_string()));
    for job in std::iter::once(lead.id).chain(followers.iter().map(|j| j.id)) {
        assert!(complete(&pool, job, "w").await.unwrap());
    }
    let running: Vec<String> = sqlx::query_scalar(crate::db::runs::RUNNING_SQL)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(!running.contains(&group.to_string()));
}

/// A member queued again after a fault runs alone: its next claim clears the group it had.
#[tokio::test]
async fn a_faulted_member_is_claimed_alone_next_time() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let a = account(&pool, "a").await;
    item(&pool, a, "e1", "statement").await;
    item(&pool, a, "e1", "statement").await;
    let lead = claim_within(&pool, "w", &verify(), &m(), 60, None)
        .await
        .unwrap()
        .unwrap();
    let key = group_key(&pool, "w", &lead).await.unwrap().unwrap();
    let followers = claim_group(&pool, "w", lead.id, &key, Uuid::new_v4(), 1, 60)
        .await
        .unwrap();
    let member = followers[0].id;
    assert!(retry_fault(&pool, member, "w", "fault").await.unwrap());
    sqlx::query("update jobs set run_after = now() where id = $1")
        .bind(member)
        .execute(&pool)
        .await
        .unwrap();
    let again = claim_within(&pool, "w2", &verify(), &m(), 60, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again.id, member);
    assert_eq!(group_of(&pool, member).await, None);
    assert!(group_key(&pool, "w2", &again).await.unwrap().is_none());
}
