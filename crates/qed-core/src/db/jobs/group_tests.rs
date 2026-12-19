use serde_json::json;

use super::*;
use crate::db::jobs::{
    MAX_INTERRUPTIONS, RoomWait, claim_within, complete, release_expired, release_held,
    retry_fault, wait_for_room,
};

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

/// One batch item of `owner`: a private candidate in `environment` with its verify job. The job
/// gets the group key whatever its style, so that only the claim's own checks keep an item out.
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
        "insert into jobs (kind, payload, cost_class, priority, group_owner, group_environment)
         values ('verify', $1, 'M', 120, $2, $3)
         returning id",
    )
    .bind(json!({"candidate": candidate, "via": "verification-batch"}))
    .bind(owner)
    .bind(environment)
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
    // The lead is claimed as any job is: the oldest first.
    sqlx::query("update jobs set run_after = now() - interval '1 minute' where id = $1")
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
            cost_class: "M".into(),
            priority: 120,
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

/// The members of a group run whose worker was killed go back on their first attempt when the
/// leases run out, and form a group again, as long as they have interruptions left. After that a
/// lease that runs out uses an attempt, and neither job leads or joins a group again.
#[tokio::test]
async fn a_cut_off_group_groups_again_until_its_interruptions_are_used() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let a = account(&pool, "a").await;
    let jobs = [
        item(&pool, a, "e1", "statement").await,
        item(&pool, a, "e1", "statement").await,
    ];
    for round in 0..=MAX_INTERRUPTIONS {
        let lead = claim_within(&pool, "w", &verify(), &m(), 60, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(lead.attempts, 1, "round {round}");
        let key = group_key(&pool, "w", &lead)
            .await
            .unwrap()
            .expect("the lead groups");
        let followers = claim_group(&pool, "w", lead.id, &key, Uuid::new_v4(), 5, 60)
            .await
            .unwrap();
        assert_eq!(followers.len(), 1, "round {round}");
        for job in jobs {
            edit(
                &pool,
                "update jobs set lease_expires_at = now() - interval '1 second' where id = $1",
                job,
            )
            .await;
        }
        assert_eq!(release_expired(&pool, false).await.unwrap(), 2);
        let used = i32::from(round == MAX_INTERRUPTIONS);
        for job in jobs {
            let (state, attempts): (String, i32) =
                sqlx::query_as("select state, attempts from jobs where id = $1")
                    .bind(job)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(
                (state.as_str(), attempts),
                ("queued", used),
                "round {round}"
            );
        }
    }
    for _ in jobs {
        let again = claim_within(&pool, "w", &verify(), &m(), 60, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(again.attempts, 2);
        assert!(group_key(&pool, "w", &again).await.unwrap().is_none());
    }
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

/// The candidate behind `job`.
async fn candidate_of(pool: &PgPool, job: Uuid) -> Uuid {
    sqlx::query_scalar("select candidate_id from verification_batch_items where job_id = $1")
        .bind(job)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn edit(pool: &PgPool, sql: &str, id: Uuid) {
    sqlx::query(sql).bind(id).execute(pool).await.unwrap();
}

/// Claims `lead`, the oldest job, as any claim does, and the group it may lead.
async fn lead_and_followers(pool: &PgPool, lead: Uuid) -> (GroupKey, Vec<Uuid>) {
    edit(
        pool,
        "update jobs set run_after = now() - interval '1 minute' where id = $1",
        lead,
    )
    .await;
    let claimed = claim_within(pool, "w", &verify(), &m(), 60, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, lead);
    let key = group_key(pool, "w", &claimed).await.unwrap().unwrap();
    let followers = claim_group(pool, "w", lead, &key, Uuid::new_v4(), 20, 60)
        .await
        .unwrap();
    (key, followers.into_iter().map(|j| j.id).collect())
}

/// Each of the claim's conditions keeps an item out of a group on its own, even with a group key
/// on its job: a public candidate, an item that is not a pair, a job a sweep made, a registry
/// recapture, another cost class, another priority, and a job that must run alone.
#[tokio::test]
async fn each_condition_of_the_claim_keeps_an_item_out() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let a = account(&pool, "a").await;
    let lead = item(&pool, a, "e1", "statement").await;
    let good = item(&pool, a, "e1", "statement").await;
    let mut out = Vec::new();
    for sql in [
        "update candidates set visibility = 'public' where id = $1",
        "update candidates set payload = jsonb_set(payload, '{spec,kind}', '\"source\"') where id = $1",
    ] {
        let job = item(&pool, a, "e1", "statement").await;
        edit(&pool, sql, candidate_of(&pool, job).await).await;
        out.push(job);
    }
    for sql in [
        "update jobs set payload = payload || '{\"environment\": \"e1\"}' where id = $1",
        "update jobs set payload = payload || '{\"registry_capture_retry\": {}}' where id = $1",
        "update jobs set cost_class = 'S' where id = $1",
        "update jobs set priority = 130 where id = $1",
        "update jobs set alone_only = true where id = $1",
        "update jobs set group_owner = null where id = $1",
    ] {
        let job = item(&pool, a, "e1", "statement").await;
        edit(&pool, sql, job).await;
        out.push(job);
    }
    // A key that disagrees with its candidate: another account's item under this account's key,
    // and an item of another environment under this environment's key (review of #274, round 2,
    // security L4).
    let b = account(&pool, "b").await;
    let other_owner = item(&pool, b, "e1", "statement").await;
    edit(
        &pool,
        &format!("update jobs set group_owner = '{a}' where id = $1"),
        other_owner,
    )
    .await;
    out.push(other_owner);
    let other_environment = item(&pool, a, "e2", "statement").await;
    edit(
        &pool,
        "update jobs set group_environment = 'e1' where id = $1",
        other_environment,
    )
    .await;
    out.push(other_environment);
    let (_, followers) = lead_and_followers(&pool, lead).await;
    assert_eq!(followers, [good]);
    for job in out {
        assert_eq!(group_of(&pool, job).await, None, "{job}");
    }
}

/// A public candidate is never grouped: it leads no group and joins none (ADR 0046, decided by
/// the owner).
#[tokio::test]
async fn a_public_candidate_is_never_grouped() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let a = account(&pool, "a").await;
    let public = item(&pool, a, "e1", "statement").await;
    let private = item(&pool, a, "e1", "statement").await;
    edit(
        &pool,
        "update candidates set visibility = 'public' where id = $1",
        candidate_of(&pool, public).await,
    )
    .await;
    edit(
        &pool,
        "update jobs set run_after = now() - interval '2 minutes' where id = $1",
        public,
    )
    .await;
    let claimed = claim_within(&pool, "w", &verify(), &m(), 60, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, public);
    assert!(group_key(&pool, "w", &claimed).await.unwrap().is_none());
    let (_, followers) = lead_and_followers(&pool, private).await;
    assert!(followers.is_empty());
    assert_eq!(group_of(&pool, public).await, None);
}

/// A member that leaves its group goes back to the queue without using its attempt, its run is
/// abandoned and its candidate queued again, it leaves the group, and it never joins a group
/// again. A lead left without followers leaves its group and counts as a run of its own.
#[tokio::test]
async fn a_member_that_leaves_its_group_runs_alone_and_counts_as_its_own_run() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let a = account(&pool, "a").await;
    let lead = item(&pool, a, "e1", "statement").await;
    let member = item(&pool, a, "e1", "statement").await;
    let (_, followers) = lead_and_followers(&pool, lead).await;
    assert_eq!(followers, [member]);
    let candidate = candidate_of(&pool, member).await;
    edit(
        &pool,
        "update candidates set state = 'running' where id = $1",
        candidate,
    )
    .await;
    sqlx::query("insert into environments (id, toolchain) values ('e1', 't')")
        .execute(&pool)
        .await
        .unwrap();
    let run = Uuid::new_v4();
    crate::db::runs::create_run(
        &pool,
        run,
        Some(candidate),
        Some(member),
        "pair",
        "qed",
        "e1",
    )
    .await
    .unwrap();
    let group = group_of(&pool, member).await.unwrap();
    assert!(!requeue_alone(&pool, member, "other", group).await.unwrap());
    assert!(
        !requeue_alone(&pool, member, "w", Uuid::new_v4())
            .await
            .unwrap()
    );
    assert!(requeue_alone(&pool, member, "w", group).await.unwrap());
    let (state, attempts, alone): (String, i32, bool) =
        sqlx::query_as("select state, attempts, alone_only from jobs where id = $1")
            .bind(member)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((state.as_str(), attempts, alone), ("queued", 0, true));
    assert_eq!(group_of(&pool, member).await, None);
    let run_state: String = sqlx::query_scalar("select state from runs where id = $1")
        .bind(run)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(run_state, "abandoned");
    let candidate_state: String = sqlx::query_scalar("select state from candidates where id = $1")
        .bind(candidate)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(candidate_state, "queued");

    // The lead, alone now, leaves its group: it and the member's next run are two runs.
    assert!(leave_group(&pool, lead, "w").await.unwrap());
    assert_eq!(group_of(&pool, lead).await, None);
    let again = claim_within(&pool, "w", &verify(), &m(), 60, Some(2))
        .await
        .unwrap()
        .unwrap();
    assert_eq!((again.id, again.attempts), (member, 1));
    assert!(group_key(&pool, "w", &again).await.unwrap().is_none());
    let runs: i64 = sqlx::query_scalar(
        "select count(distinct coalesce(run_group, id)) from jobs
         where state = 'running' and kind = 'verify'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(runs, 2);
}

/// Review of #274, round 2: a member sent to run alone keeps its mark on every way back to the
/// queue: a wait for room, a stopping worker's release, a lease that ran out, a retried fault.
/// None of them makes it a lead or a follower again.
#[tokio::test]
async fn a_mark_to_run_alone_survives_every_way_back_to_the_queue() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let a = account(&pool, "a").await;
    let lead = item(&pool, a, "e1", "statement").await;
    let member = item(&pool, a, "e1", "statement").await;
    let (_, followers) = lead_and_followers(&pool, lead).await;
    assert_eq!(followers, [member]);
    assert!(complete(&pool, lead, "w").await.unwrap());
    let group = group_of(&pool, member).await.unwrap();
    assert!(requeue_alone(&pool, member, "w", group).await.unwrap());
    let claim_member = || async {
        edit(
            &pool,
            "update jobs set run_after = now() - interval '1 minute', max_attempts = 9
             where id = $1",
            member,
        )
        .await;
        let job = claim_within(&pool, "w", &verify(), &m(), 60, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.id, member);
        assert!(group_key(&pool, "w", &job).await.unwrap().is_none());
        job
    };
    let marked = || async {
        sqlx::query_scalar::<_, bool>("select alone_only from jobs where id = $1")
            .bind(member)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    claim_member().await;
    let waited = wait_for_room(&pool, member, "w", "no room", 0, 3600).await;
    assert!(matches!(waited, Ok(Some(RoomWait::Queued { .. }))));
    assert!(marked().await, "a wait for room");
    claim_member().await;
    assert_eq!(
        release_held(&pool, "w", "stopped", &[], false)
            .await
            .unwrap(),
        1
    );
    assert!(marked().await, "a stopping worker's release");
    claim_member().await;
    edit(
        &pool,
        "update jobs set lease_expires_at = now() - interval '1 second' where id = $1",
        member,
    )
    .await;
    release_expired(&pool, false).await.unwrap();
    assert!(marked().await, "a lease that ran out");
    claim_member().await;
    assert!(retry_fault(&pool, member, "w", "a fault").await.unwrap());
    assert!(marked().await, "a retried fault");
}

/// Review of #278, round 1 (security): the group's end puts back again a member whose early
/// put-back reported an error. When that write had committed, the same worker may already run the
/// member alone; the second put-back must not take that run's job away.
#[tokio::test]
async fn rv278_a_second_put_back_leaves_the_members_run_alone() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let a = account(&pool, "a").await;
    let lead = item(&pool, a, "e1", "statement").await;
    let member = item(&pool, a, "e1", "statement").await;
    let (_, followers) = lead_and_followers(&pool, lead).await;
    assert_eq!(followers, [member]);
    assert!(complete(&pool, lead, "w").await.unwrap());
    let group = group_of(&pool, member).await.unwrap();
    // The early put-back committed; the group saw an error and keeps the member to retry.
    assert!(requeue_alone(&pool, member, "w", group).await.unwrap());
    // The same worker's next slot claims the member and runs it alone.
    edit(
        &pool,
        "update jobs set run_after = now() - interval '1 minute' where id = $1",
        member,
    )
    .await;
    let job = claim_within(&pool, "w", &verify(), &m(), 60, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(job.id, member);
    assert!(group_key(&pool, "w", &job).await.unwrap().is_none());
    // The group run ends and retries the put-back.
    let retried = requeue_alone(&pool, member, "w", group).await.unwrap();
    let state: String = sqlx::query_scalar("select state from jobs where id = $1")
        .bind(member)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(
        !retried && state == "running",
        "the retry put back the job of the run alone (retried {retried}, state {state})"
    );
}

/// Review of #278, round 1 (correctness L1): a member sent alone keeps its place in the queue, in
/// the fixed claim and in the elastic one: it is claimed before items of its account accepted
/// after it, so that its run alone waits for no backlog.
#[tokio::test]
async fn a_member_sent_alone_keeps_its_place_in_the_queue() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let a = account(&pool, "a").await;
    let lead = item(&pool, a, "e1", "statement").await;
    let first = item(&pool, a, "e1", "statement").await;
    let second = item(&pool, a, "e1", "statement").await;
    for (job, ago) in [(first, 50), (second, 40)] {
        sqlx::query("update jobs set run_after = now() - make_interval(secs => $2) where id = $1")
            .bind(job)
            .bind(ago as f64)
            .execute(&pool)
            .await
            .unwrap();
    }
    let (_, followers) = lead_and_followers(&pool, lead).await;
    assert_eq!(followers, [first, second]);
    let group = group_of(&pool, first).await.unwrap();
    let backlog = item(&pool, a, "e1", "statement").await;
    edit(
        &pool,
        "update jobs set run_after = now() - interval '10 seconds' where id = $1",
        backlog,
    )
    .await;
    for job in [first, second] {
        assert!(requeue_alone(&pool, job, "w", group).await.unwrap());
    }
    let fixed = claim_within(&pool, "w", &verify(), &m(), 60, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fixed.id, first, "the fixed claim");
    let classes =
        crate::db::jobs::ElasticClasses::new(&[("S".to_string(), 1), ("M".to_string(), 6)].into())
            .unwrap();
    let elastic = crate::db::jobs::claim_elastic(&pool, "w", &verify(), &classes, 60, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(elastic.job.id, second, "the elastic claim");
}

/// The follower claim runs under the claim lock of every worker. With 60,000 ready items of one
/// account ahead in the queue, it reads that account's followers in claim order and stops at the
/// group's size, and it reads almost nothing for an account with one ready item behind them, or
/// with none.
#[tokio::test]
async fn claiming_followers_reads_only_the_groups_size() -> anyhow::Result<()> {
    let Some(pool) = crate::db::testdb::pool().await else {
        return Ok(());
    };
    let (a, b, c) = (
        account(&pool, "a").await,
        account(&pool, "b").await,
        account(&pool, "c").await,
    );
    sqlx::query(
        "insert into sources (id, name, kind) values ('verification-requests', 'r', 'submissions')
         on conflict (id) do nothing",
    )
    .execute(&pool)
    .await?;
    // A batch holds at most 100 items: 600 batches of 100, each pair with 2 kB of text.
    let text = "x".repeat(2000);
    sqlx::query(
        "with b as (
            insert into verification_batches
                (owner_id, request_id, request_sha256, item_count, body_bytes)
            select $1, gen_random_uuid(), repeat('0', 64), 100, 1 from generate_series(1, 600)
            returning id
         ), bn as (
            select id, row_number() over () - 1 as n from b
         ), c as (
            insert into candidates (source_id, external_id, kind, owner_id, payload, state, visibility)
            select 'verification-requests', gen_random_uuid()::text, 'pair', $1,
                   jsonb_build_object('environment', 'e1', 'spec',
                       jsonb_build_object('kind', 'pair', 'style', 'statement', 'text', $2::text)),
                   'queued', 'private'
            from generate_series(1, 60000)
            returning id
         ), cn as (
            select id, row_number() over () - 1 as k from c
         ), j as (
            insert into jobs (kind, payload, cost_class, priority, group_owner, group_environment)
            select 'verify', jsonb_build_object('candidate', id, 'via', 'verification-batch'),
                   'M', 120, $1, 'e1'
            from cn
            returning id, payload
         )
         insert into verification_batch_items (batch_id, ordinal, client_key, candidate_id, job_id)
         select bn.id, cn.k % 100, j.id::text, cn.id, j.id
         from j
         join cn on cn.id = (j.payload->>'candidate')::uuid
         join bn on bn.n = cn.k / 100",
    )
    .bind(a)
    .bind(&text)
    .execute(&pool)
    .await?;
    item(&pool, c, "e1", "statement").await;
    for table in ["jobs", "candidates", "verification_batch_items"] {
        sqlx::query(&format!("analyze {table}"))
            .execute(&pool)
            .await?;
    }
    for (owner, rows, most) in [(a, 49_u32, 1500), (b, 0, 50), (c, 1, 50)] {
        let mut tx = pool.begin().await?;
        let plan: serde_json::Value = sqlx::query_scalar(&format!(
            "explain (analyze, buffers, format json) {FOLLOWER_IDS}"
        ))
        .bind("M")
        .bind(owner)
        .bind("e1")
        .bind(49_i64)
        .bind(120_i32)
        .fetch_one(&mut *tx)
        .await?;
        let root = &plan[0]["Plan"];
        let buffers = root["Shared Hit Blocks"].as_u64().unwrap()
            + root["Shared Read Blocks"].as_u64().unwrap();
        eprintln!("followers of {owner}: {buffers} blocks");
        // Some servers report rows as a float (49.0), others as an integer.
        assert_eq!(
            root["Actual Rows"].as_f64(),
            Some(f64::from(rows)),
            "{plan}"
        );
        assert!(!plan.to_string().contains("Seq Scan"), "{plan}");
        assert!(buffers < most, "{buffers} blocks: {plan}");
        tx.rollback().await?;
    }
    Ok(())
}
