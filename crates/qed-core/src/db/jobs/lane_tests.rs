//! Checks against production's shape: about 7,900 queued batch jobs, a room of three runs that
//! batch work fills, and checks that arrive meanwhile; with room held for checks and without.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::PgListener;
use uuid::Uuid;

use super::*;
use crate::db::jobs::{
    ElasticClasses, INTERACTIVE_PRIORITY, Job, NewJob, claim_elastic_reserving,
    claim_within_reserving, complete, enqueue,
};

fn kinds() -> Vec<String> {
    ["verify", "sweep", "ingest", "publish"]
        .map(String::from)
        .to_vec()
}

fn classes() -> Vec<String> {
    ["S", "M", "L"].map(String::from).to_vec()
}

fn production() -> ElasticClasses {
    ElasticClasses::new(&BTreeMap::from([
        ("S".into(), 1),
        ("M".into(), 6),
        ("L".into(), 1),
        ("XL".into(), 0),
    ]))
    .unwrap()
}

/// `n` ready batch verify jobs of `class` at the registry's priority, the oldest ready an hour ago.
async fn backlog(pool: &PgPool, class: &str, n: i64) {
    sqlx::query(
        "insert into jobs (kind, priority, cost_class, run_after)
         select 'verify', 100, $1, now() - interval '1 hour' + make_interval(secs => g)
         from generate_series(1, $2) g",
    )
    .bind(class)
    .bind(n)
    .execute(pool)
    .await
    .unwrap();
}

/// A learner's check as `native::enqueue` queues it.
async fn check(pool: &PgPool) -> Uuid {
    let mut job = NewJob::new("verify", json!({"via": "native", "course": true}));
    job.cost_class = "S";
    job.priority = INTERACTIVE_PRIORITY;
    enqueue(pool, job).await.unwrap()
}

/// A claim of every class within a room of `room` runs, `held` of them for checks.
async fn claim(pool: &PgPool, room: i64, held: i64) -> Option<Job> {
    claim_within_reserving(pool, "w", &kinds(), &classes(), 60, Some(room), held)
        .await
        .unwrap()
}

fn is_check(job: &Option<Job>) -> bool {
    job.as_ref().is_some_and(|j| j.payload.get("via").is_some())
}

/// Room held for checks is never batch work's; a check still borrows a slot batch work leaves, by
/// the rules of #319; and zero holds nothing.
#[tokio::test]
async fn room_held_for_checks_is_never_taken_by_batch_work() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    backlog(&pool, "M", 7_000).await;
    backlog(&pool, "S", 900).await;
    // A room of 3 with 1 held: batch work takes 2.
    let mut batch = vec![];
    for _ in 0..2 {
        let job = claim(&pool, 3, 1).await;
        assert!(job.is_some() && !is_check(&job), "{job:?}");
        batch.push(job.unwrap().id);
    }
    assert!(claim(&pool, 3, 1).await.is_none(), "the third run is held");
    // Holding none, the same claim lends it to batch work, as #319 does.
    let lent = claim(&pool, 3, 0).await;
    assert!(lent.is_some() && !is_check(&lent), "{lent:?}");
    assert!(complete(&pool, lent.unwrap().id, "w").await.unwrap());
    // A check takes the held run though batch work waits, and the room is then full.
    let (first, second) = (check(&pool).await, check(&pool).await);
    assert_eq!(claim(&pool, 3, 1).await.map(|j| j.id), Some(first));
    assert!(claim(&pool, 3, 1).await.is_none(), "the room is full");
    // A batch run ends: the next check borrows its slot first, as without held room.
    assert!(complete(&pool, batch[0], "w").await.unwrap());
    assert_eq!(claim(&pool, 3, 1).await.map(|j| j.id), Some(second));
    // A check ends: with no check waiting, batch work takes the slot within its part.
    assert!(complete(&pool, first, "w").await.unwrap());
    let next = claim(&pool, 3, 1).await;
    assert!(next.is_some() && !is_check(&next), "{next:?}");
    assert!(claim(&pool, 3, 1).await.is_none());
}

/// The elastic claim, which production runs, holds room for checks the same way.
#[tokio::test]
async fn the_elastic_claim_holds_room_for_checks_too() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    backlog(&pool, "M", 7_000).await;
    backlog(&pool, "S", 900).await;
    let elastic = |held: i64| {
        let pool = pool.clone();
        async move {
            claim_elastic_reserving(&pool, "w", &kinds(), &production(), 60, Some(3), held)
                .await
                .unwrap()
                .map(|c| c.job)
        }
    };
    for _ in 0..2 {
        let job = elastic(1).await;
        assert!(job.is_some() && !is_check(&job), "{job:?}");
    }
    assert!(elastic(1).await.is_none(), "the third run is held");
    let first = check(&pool).await;
    assert_eq!(elastic(1).await.map(|j| j.id), Some(first));
    assert!(elastic(1).await.is_none(), "the room is full");
    assert!(complete(&pool, first, "w").await.unwrap());
    // Holding none, batch work takes the third run, as #319 does.
    let lent = elastic(0).await;
    assert!(lent.is_some() && !is_check(&lent), "{lent:?}");
}

/// The claim of a check alone, which runs while the rest of the room is held, reads only the few
/// interactive jobs, never the batch backlog or the checks that ended.
#[tokio::test]
async fn the_claim_of_a_check_alone_reads_no_backlog() -> anyhow::Result<()> {
    let Some(pool) = crate::db::testdb::pool().await else {
        return Ok(());
    };
    backlog(&pool, "M", 100_000).await;
    sqlx::query(
        "insert into jobs (kind, state, cost_class, priority, finished_at)
         select 'verify', 'done', 'S', -100, now() - make_interval(secs => g)
         from generate_series(1, 100000) g",
    )
    .execute(&pool)
    .await?;
    for _ in 0..3 {
        check(&pool).await;
    }
    sqlx::query("analyze jobs").execute(&pool).await?;
    let mut tx = pool.begin().await?;
    let plan: Value = sqlx::query_scalar(&format!(
        "explain (analyze, buffers, format json) {}",
        super::super::CLAIM_INTERACTIVE
    ))
    .bind("w")
    .bind(kinds())
    .bind(60.0)
    .bind(classes())
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    let blocks = |node: &Value| {
        node["Shared Hit Blocks"].as_u64().unwrap_or(0)
            + node["Shared Read Blocks"].as_u64().unwrap_or(0)
    };
    // What the claim reads to choose the job: the update's subquery. The update itself writes the
    // row and each index of `jobs`, which depends on their pages and not on the backlog.
    let root = &plan[0]["Plan"];
    let choice = root["Plans"]
        .as_array()
        .and_then(|plans| {
            plans
                .iter()
                .find(|p| p["Parent Relationship"] == "InitPlan")
        })
        .expect("the claim chooses its job in a subquery");
    eprintln!(
        "claim of a check alone: {} shared blocks to choose, {} in all",
        blocks(choice),
        blocks(root)
    );
    assert!(blocks(choice) < 100, "{plan}");
    Ok(())
}

async fn listen(pool: &PgPool, channel: &str) -> PgListener {
    let mut l = PgListener::connect_with(pool).await.unwrap();
    l.listen(channel).await.unwrap();
    l
}

/// The next notification whose payload is `id`, within `within`. Tests share the database, and a
/// channel is the database's, so other tests' notifications are passed over.
async fn heard(l: &mut PgListener, id: Uuid, within: Duration) -> Option<Duration> {
    let started = Instant::now();
    let want = id.to_string();
    let deadline = started + within;
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        match tokio::time::timeout(left, l.recv()).await {
            Ok(Ok(n)) if n.payload() == want => return Some(started.elapsed()),
            Ok(Ok(_)) => {}
            Ok(Err(e)) => panic!("listening failed: {e}"),
            Err(_) => return None,
        }
    }
}

/// Every way a job becomes a queued check announces it once committed: queued as one, a resend
/// that raises a draft's batch job, a retry that queues it again. A lease's renewal, batch work and
/// a job that is not queued announce nothing.
#[tokio::test]
async fn a_queued_check_is_announced() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let mut l = listen(&pool, INTERACTIVE_CHANNEL).await;
    let id = check(&pool).await;
    let latency = heard(&mut l, id, Duration::from_secs(5))
        .await
        .expect("a new check is announced");
    eprintln!("notification after commit: {latency:?}");
    // Batch work, and a check raised from it as a resend does.
    let batch = enqueue(&pool, NewJob::new("verify", json!({"via": "native"})))
        .await
        .unwrap();
    assert!(
        heard(&mut l, batch, Duration::from_millis(300))
            .await
            .is_none()
    );
    sqlx::query("update jobs set priority = $2 where id = $1")
        .bind(batch)
        .bind(INTERACTIVE_PRIORITY)
        .execute(&pool)
        .await
        .unwrap();
    assert!(heard(&mut l, batch, Duration::from_secs(5)).await.is_some());
    // Claimed, renewed and ended: nothing; queued again after a fault: announced.
    // Class S: the raised job is class M, and #319's order puts M first at equal priority.
    let job = claim_within_reserving(&pool, "w", &kinds(), &["S".into()], 60, Some(1), 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(job.id, id);
    assert!(
        crate::db::jobs::heartbeat(&pool, id, "w", job.locked_at, 60)
            .await
            .unwrap()
    );
    assert!(
        heard(&mut l, id, Duration::from_millis(300))
            .await
            .is_none()
    );
    assert!(
        crate::db::jobs::retry_fault(&pool, id, "w", "out of memory")
            .await
            .unwrap()
    );
    assert!(heard(&mut l, id, Duration::from_secs(5)).await.is_some());
}

/// A candidate's new state and each step of its runs are announced on the check channel with the
/// candidate's id, so that a page that follows it reads it again.
#[tokio::test]
async fn what_a_person_follows_is_announced() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
        .execute(&pool)
        .await
        .unwrap();
    let (empty, none) = (json!({}), json!([]));
    crate::db::registry::upsert_environment(
        &pool,
        &crate::db::registry::EnvironmentRow {
            id: "e",
            toolchain: "t",
            packages: &empty,
            image_digest: None,
            kernels: &none,
            kernel_profile: "p",
            reference_sha256: "r",
        },
    )
    .await
    .unwrap();
    let candidate = |name: &'static str, visibility: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, Uuid>(
                "insert into candidates (source_id, external_id, kind, payload, state, visibility)
                 values ('s', $1, 'build', '{}', 'queued', $2) returning id",
            )
            .bind(name)
            .bind(visibility)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let c = candidate("x", "private").await;
    let public = candidate("y", "public").await;
    let mut l = listen(&pool, CHECK_CHANNEL).await;
    // Its interactive verify job is claimed, and its state changes.
    let job = enqueue(
        &pool,
        NewJob {
            priority: INTERACTIVE_PRIORITY,
            cost_class: "S",
            ..NewJob::new("verify", json!({"candidate": c}))
        },
    )
    .await
    .unwrap();
    assert!(heard(&mut l, c, Duration::from_millis(300)).await.is_none());
    let claimed = claim(&pool, 1, 1).await;
    assert_eq!(claimed.map(|c| c.id), Some(job));
    assert!(heard(&mut l, c, Duration::from_secs(5)).await.is_some());
    sqlx::query("update candidates set state = 'running' where id = $1")
        .bind(c)
        .execute(&pool)
        .await
        .unwrap();
    assert!(heard(&mut l, c, Duration::from_secs(5)).await.is_some());
    // Batch work's candidates are public: nobody follows them at the screen.
    sqlx::query("update candidates set state = 'running' where id = $1")
        .bind(public)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        heard(&mut l, public, Duration::from_millis(300))
            .await
            .is_none()
    );
    // The same state again is no change.
    sqlx::query("update candidates set state = 'running', reason = 'x' where id = $1")
        .bind(c)
        .execute(&pool)
        .await
        .unwrap();
    assert!(heard(&mut l, c, Duration::from_millis(300)).await.is_none());
    let run = Uuid::new_v4();
    crate::db::runs::create_run(&pool, run, Some(c), None, "project", "qed", "e")
        .await
        .unwrap();
    sqlx::query(
        "insert into run_steps (run_id, idx, name, kind, state) values ($1, 0, 'build', 'build', 'running')",
    )
    .bind(run)
    .execute(&pool)
    .await
    .unwrap();
    assert!(heard(&mut l, c, Duration::from_secs(5)).await.is_some());
    sqlx::query("update run_steps set state = 'done' where run_id = $1")
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
    assert!(heard(&mut l, c, Duration::from_secs(5)).await.is_some());
}

/// From the commit of a check to its claim, woken by the one listener a worker holds: what a
/// person waits before the run starts, when a run is free for the check. Before, the same check
/// waited for the next poll, up to 2 s, and with no room held, for a batch run to end once batch
/// work filled the room (`interactive_tests`).
#[tokio::test]
async fn a_check_is_claimed_within_milliseconds_of_its_commit() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    backlog(&pool, "M", 7_900).await;
    let mut l = listen(&pool, INTERACTIVE_CHANNEL).await;
    let mut took = Vec::new();
    for _ in 0..20 {
        let started = Instant::now();
        let id = check(&pool).await;
        let committed = started.elapsed();
        assert!(heard(&mut l, id, Duration::from_secs(5)).await.is_some());
        // One run, held for checks: batch work's turn cannot take it.
        let claim = claim(&pool, 1, 1).await.expect("the held run is free");
        assert_eq!(claim.id, id);
        took.push(started.elapsed().saturating_sub(committed));
        assert!(complete(&pool, id, "w").await.unwrap());
    }
    took.sort();
    let (p50, p95) = (took[took.len() / 2], took[took.len() * 95 / 100]);
    eprintln!(
        "commit to claim p50 {p50:?}, p95 {p95:?}, max {:?}",
        took[took.len() - 1]
    );
    assert!(p50 < Duration::from_millis(500), "{took:?}");
}
