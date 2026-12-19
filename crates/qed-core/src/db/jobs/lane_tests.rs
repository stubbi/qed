//! The interactive lane against production's shape: about 7,900 queued batch jobs, a room of three
//! runs that batch work fills, and checks that arrive meanwhile.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::PgListener;
use uuid::Uuid;

use super::*;
use crate::db::jobs::{
    ElasticClasses, INTERACTIVE_PRIORITY, NewJob, claim_elastic_batch, complete, enqueue,
};

fn kinds() -> Vec<String> {
    ["verify", "sweep", "ingest", "publish"]
        .map(String::from)
        .to_vec()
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

async fn state(pool: &PgPool, id: Uuid) -> String {
    sqlx::query_scalar("select state from jobs where id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// With batch work filling its room and 7,900 batch jobs queued, a check is claimed by the lane at
/// once; no batch claim ever takes a check, and the lane never takes batch work. Each side counts
/// only its own runs against its own room.
#[tokio::test]
async fn the_lane_and_batch_work_never_take_each_others_room() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    backlog(&pool, "M", 7_000).await;
    backlog(&pool, "S", 900).await;
    // Batch work fills a batch room of 3.
    for _ in 0..3 {
        let job = claim_batch_within(&pool, "w", &kinds(), &["M".into()], 60, Some(3))
            .await
            .unwrap()
            .expect("batch work is claimed within its room");
        assert!(job.payload.get("via").is_none());
    }
    assert!(
        claim_batch_within(&pool, "w", &kinds(), &["M".into()], 60, Some(3))
            .await
            .unwrap()
            .is_none(),
        "the batch room is full"
    );
    let first = check(&pool).await;
    let second = check(&pool).await;
    // A batch claim never takes a check, not even with room and no batch work of its class.
    assert!(
        claim_batch_within(&pool, "w", &kinds(), &["L".into()], 60, Some(10))
            .await
            .unwrap()
            .is_none()
    );
    let elastic = claim_elastic_batch(&pool, "w", &kinds(), &production(), 60, Some(10))
        .await
        .unwrap()
        .expect("the elastic batch claim takes batch work");
    assert!(
        elastic.job.payload.get("via").is_none(),
        "{:?}",
        elastic.job
    );
    assert_eq!(state(&pool, first).await, "queued");
    // The lane takes the oldest check though batch work fills its room, and only within its own.
    let taken = claim_interactive(&pool, "lane", 60, Some(1))
        .await
        .unwrap()
        .expect("the lane takes a check");
    assert_eq!(taken.job.id, first);
    assert!(
        taken.waited_ms >= 0 && taken.waited_ms < 60_000,
        "{taken:?}"
    );
    assert!(
        claim_interactive(&pool, "lane", 60, Some(1))
            .await
            .unwrap()
            .is_none(),
        "the lane's room of 1 is full"
    );
    // A running check holds no batch room: batch work still has its 3 runs plus the elastic one.
    let batch_running: i64 = sqlx::query_scalar(BATCH_RUNNING)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(batch_running, 4);
    let lane_running: i64 = sqlx::query_scalar(LANE_RUNNING)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(lane_running, 1);
    assert!(complete(&pool, first, "lane").await.unwrap());
    let next = claim_interactive(&pool, "lane", 60, Some(1))
        .await
        .unwrap()
        .expect("the next check takes the freed place");
    assert_eq!(next.job.id, second);
    // With nothing interactive queued, the lane takes nothing, whatever batch work waits.
    assert!(complete(&pool, second, "lane").await.unwrap());
    assert!(
        claim_interactive(&pool, "lane", 60, Some(5))
            .await
            .unwrap()
            .is_none()
    );
}

/// The lane's claim and its count read only the few interactive jobs, never the batch backlog or
/// the jobs that ended.
#[tokio::test]
async fn the_lanes_claim_reads_no_backlog() -> anyhow::Result<()> {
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
    for (name, sql, binds) in [
        ("claim", CLAIM_INTERACTIVE, true),
        ("lane count", LANE_RUNNING, false),
        ("batch count", BATCH_RUNNING, false),
    ] {
        let mut tx = pool.begin().await?;
        let explain = format!("explain (analyze, buffers, format json) {sql}");
        let mut q = sqlx::query_scalar::<_, Value>(&explain);
        if binds {
            q = q.bind("w").bind(60.0);
        }
        let plan = q.fetch_one(&mut *tx).await?;
        let root = &plan[0]["Plan"];
        let buffers = root["Shared Hit Blocks"].as_u64().unwrap_or(0)
            + root["Shared Read Blocks"].as_u64().unwrap_or(0);
        eprintln!("lane {name}: {buffers} shared blocks");
        assert!(buffers < 100, "{name}: {buffers} blocks: {plan}");
        tx.rollback().await?;
    }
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
async fn a_queued_check_is_announced_to_the_lane() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let mut l = listen(&pool, INTERACTIVE_CHANNEL).await;
    let id = check(&pool).await;
    let latency = heard(&mut l, id, Duration::from_secs(5))
        .await
        .expect("a new check is announced");
    eprintln!("lane notification after commit: {latency:?}");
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
    let job = claim_interactive(&pool, "w", 60, None)
        .await
        .unwrap()
        .unwrap()
        .job;
    assert_eq!(job.id, id);
    assert!(
        crate::db::jobs::heartbeat(&pool, id, "w", 60)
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
    let claimed = claim_interactive(&pool, "w", 60, Some(1)).await.unwrap();
    assert_eq!(claimed.map(|c| c.job.id), Some(job));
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

/// From the commit of a check to the lane's claim of it, with the lane's one listener: what a
/// person waits before the run starts, when the lane has room. Before the lane, the same check
/// waited for a batch run to end (`interactive_tests`) and for the next poll, up to 2 s.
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
        let claim = claim_interactive(&pool, "w", 60, Some(1))
            .await
            .unwrap()
            .expect("the lane has room");
        assert_eq!(claim.job.id, id);
        took.push(started.elapsed().saturating_sub(committed));
        assert!(complete(&pool, id, "w").await.unwrap());
    }
    took.sort();
    let (p50, p95) = (took[took.len() / 2], took[took.len() * 95 / 100]);
    eprintln!(
        "lane: commit to claim p50 {p50:?}, p95 {p95:?}, max {:?}",
        took[took.len() - 1]
    );
    assert!(p50 < Duration::from_millis(500), "{took:?}");
}
