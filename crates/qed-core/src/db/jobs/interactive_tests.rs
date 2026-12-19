//! Interactive jobs, such as a learner's check, go before batch work ([`INTERACTIVE_PRIORITY`]),
//! and batch work keeps a turn ([`BATCH_TURN`]). The room and classes are production's: about
//! three runs fit at once, and `QED_CLASSES=S=1,M=6,L=1,XL=0` with elastic small classes.

use super::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn production() -> ElasticClasses {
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

/// A learner's check as `native::enqueue` queues it: a small interactive verify job, ready now.
async fn check(pool: &PgPool) -> Uuid {
    let mut job = NewJob::new("verify", json!({"via": "native", "course": true}));
    job.cost_class = "S";
    job.priority = INTERACTIVE_PRIORITY;
    enqueue(pool, job).await.unwrap()
}

/// End a running job as the worker does. No run is recorded: what counts is that the job ended,
/// and a job can end without a run.
async fn end(pool: &PgPool, job: Uuid) {
    assert!(complete(pool, job, "w").await.unwrap());
}

async fn elastic(pool: &PgPool, room: i64) -> Option<ElasticClaim> {
    claim_elastic(pool, "w", &kinds(), &production(), 60, Some(room))
        .await
        .unwrap()
}

async fn count(pool: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

/// Before, a check queued at priority 300 behind every ready batch job: the elastic claimer takes
/// the oldest class candidate first, and lends the S slot a sweep holds only once no class with
/// room has work. Now it is claimed next, by both claim paths.
#[tokio::test]
async fn a_check_is_claimed_before_a_thousand_ready_batch_jobs() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    backlog(&pool, "M", 900).await;
    backlog(&pool, "S", 100).await;
    // A sweep holds the one S reservation.
    let mut sweep = NewJob::new("sweep", json!({}));
    sweep.cost_class = "S";
    sweep.priority = 300;
    let sweep = enqueue(&pool, sweep).await.unwrap();
    sqlx::query(
        "update jobs set state = 'running', locked_by = 'w', attempts = 1,
                lease_expires_at = now() + interval '1 minute'
         where id = $1",
    )
    .bind(sweep)
    .execute(&pool)
    .await
    .unwrap();

    let first = check(&pool).await;
    let next = elastic(&pool, 3).await.unwrap();
    assert_eq!(
        next.job.id, first,
        "the check goes before 1,000 older batch jobs"
    );
    assert!(next.borrowed, "the sweep holds the S reservation");

    let second = check(&pool).await;
    let next = claim_within(&pool, "w", &kinds(), &["S".into()], 60, Some(3))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        next.id, second,
        "the fixed S loop takes the check first too"
    );
    assert_eq!(
        count(
            &pool,
            "select count(*) from jobs where state = 'queued' and priority >= 0"
        )
        .await,
        1000
    );
}

/// Every slot of the room runs batch work. A check waits for no more than the next run to end.
#[tokio::test]
async fn a_check_takes_the_next_free_slot_when_every_slot_is_busy() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    backlog(&pool, "M", 1000).await;
    backlog(&pool, "S", 100).await;
    let mut running = Vec::new();
    for _ in 0..3 {
        running.push(elastic(&pool, 3).await.unwrap().job.id);
    }
    let first = check(&pool).await;
    assert!(elastic(&pool, 3).await.is_none(), "no slot is free");
    end(&pool, running[0]).await;
    assert_eq!(elastic(&pool, 3).await.unwrap().job.id, first);

    let second = check(&pool).await;
    end(&pool, running[1]).await;
    let next = claim_within(&pool, "w", &kinds(), &["S".into()], 60, Some(3))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.id, second, "the fixed claim path does the same");
}

/// More checks arrive in every round than the room can take, and the run that started first ends
/// first. Batch work is never at no run for two rounds in a row: when it runs none and a check's
/// run ends, it takes that slot. With a room of one, checks and batch work alternate.
#[tokio::test]
async fn a_stream_of_checks_cannot_hold_batch_work_at_no_run() {
    for room in [1i64, 3] {
        let Some(pool) = crate::db::testdb::pool().await else {
            return;
        };
        backlog(&pool, "M", 1000).await;
        let rounds = 24;
        let mut running: Vec<Uuid> = Vec::new();
        let mut at_zero_before = false;
        for round in 0..rounds {
            check(&pool).await;
            check(&pool).await;
            while let Some(claim) = elastic(&pool, room).await {
                running.push(claim.job.id);
            }
            assert_eq!(running.len() as i64, room, "room {room}, round {round}");
            let batch = count(
                &pool,
                "select count(*) from jobs where state = 'running' and priority >= 0",
            )
            .await;
            assert!(
                batch > 0 || !at_zero_before,
                "room {room}, round {round}: checks held batch work at no run"
            );
            at_zero_before = batch == 0;
            end(&pool, running.remove(0)).await;
        }
        let started = |sql| count(&pool, sql);
        let batch =
            started("select count(*) from jobs where state <> 'queued' and priority >= 0").await;
        let checks =
            started("select count(*) from jobs where state <> 'queued' and priority < 0").await;
        assert!(
            batch >= rounds / 6 && checks >= batch,
            "room {room}: {batch} batch runs and {checks} checks started in {rounds} rounds"
        );
    }
}

/// The turn of batch work reads the running jobs and one end of `jobs_verify_ended`, and where a
/// check stands and a sender's share read only the interactive jobs and the draft's own, however
/// many jobs ended before and however many batch jobs wait. A check that waits out a backoff or for room says so.
#[tokio::test]
async fn the_turn_and_the_checks_ahead_read_no_backlog() -> anyhow::Result<()> {
    let Some(pool) = crate::db::testdb::pool().await else {
        return Ok(());
    };
    sqlx::query(
        "insert into jobs (kind, state, priority, finished_at)
         select 'verify', 'done', case when g % 20 = 0 then -100 else 100 end,
                now() - make_interval(secs => random() * 86400)
         from generate_series(1, 100000) g",
    )
    .execute(&pool)
    .await?;
    backlog(&pool, "M", 100000).await;
    let mut drafts = Vec::new();
    for n in 0..4 {
        let draft = Uuid::from_u128(n + 1).to_string();
        let mut job = NewJob::new("verify", json!({"candidate": draft}));
        job.priority = INTERACTIVE_PRIORITY;
        job.cost_class = "S";
        enqueue(&pool, job).await?;
        drafts.push(draft);
    }
    // The fourth waits out a backoff after a fault.
    sqlx::query(
        "update jobs set run_after = now() + interval '1 minute', attempts = 1
         where payload->>'candidate' = $1",
    )
    .bind(&drafts[3])
    .execute(&pool)
    .await?;
    let batch = Uuid::from_u128(9).to_string();
    sqlx::query(
        "update jobs set payload = jsonb_build_object('candidate', $1::text)
         where id = (select id from jobs where state = 'queued' and priority >= 0 limit 1)",
    )
    .bind(&batch)
    .execute(&pool)
    .await?;
    sqlx::query("analyze jobs").execute(&pool).await?;

    let ahead = |draft: &str| {
        let (pool, draft) = (pool.clone(), draft.to_string());
        async move {
            sqlx::query_as::<_, (i64, Option<String>)>(crate::db::learn::AHEAD_SQL)
                .bind(draft)
                .fetch_optional(&pool)
                .await
                .unwrap()
        }
    };
    assert_eq!(ahead(&drafts[0]).await, Some((0, None)));
    assert_eq!(ahead(&drafts[2]).await, Some((2, None)));
    assert_eq!(ahead(&drafts[3]).await.unwrap().1.as_deref(), Some("retry"));
    assert_eq!(ahead(&batch).await, None, "batch work counts nothing");
    sqlx::query(
        "insert into room_readings (cost_class, full_since, why, qed_runs, read_at, fresh_until)
         values ('S', now(), 'no room', true, now(), now() + interval '1 minute')",
    )
    .execute(&pool)
    .await?;
    assert_eq!(ahead(&drafts[0]).await, Some((0, Some("room".into()))));

    for (sql, draft) in [
        (BATCH_TURN, None),
        (crate::db::learn::AHEAD_SQL, Some(&drafts[2])),
    ] {
        let explain = format!("explain (analyze, buffers, format json) {sql}");
        let mut query = sqlx::query_scalar::<_, Value>(&explain);
        if let Some(draft) = draft {
            query = query.bind(draft);
        }
        let plan = query.fetch_one(&pool).await?;
        let root = &plan[0]["Plan"];
        let buffers = root["Shared Hit Blocks"].as_u64().unwrap()
            + root["Shared Read Blocks"].as_u64().unwrap();
        eprintln!("{buffers} shared blocks: {sql}");
        assert!(buffers < 100, "{buffers} buffers: {plan}");
    }
    // A sender's share reads the interactive jobs only.
    for sql in [
        crate::db::native::OWNER_ACTIVE,
        crate::db::learn::LEARNER_ACTIVE,
    ] {
        let plan: Value =
            sqlx::query_scalar(&format!("explain (analyze, buffers, format json) {sql}"))
                .bind(Uuid::nil())
                .fetch_one(&pool)
                .await?;
        let root = &plan[0]["Plan"];
        let buffers = root["Shared Hit Blocks"].as_u64().unwrap()
            + root["Shared Read Blocks"].as_u64().unwrap();
        eprintln!("{buffers} shared blocks: {sql}");
        assert!(buffers < 100, "{buffers} buffers: {plan}");
    }
    Ok(())
}

/// Checks and drafts queued before they became interactive move ahead once. Batch work, a sweep's
/// or a retry's job of a draft, even one an open learner check names (a check nobody reads stays
/// open), and running and ended jobs keep their priority, and a second run of the migration
/// changes nothing.
#[tokio::test]
async fn the_migration_moves_queued_checks_ahead_of_batch_work() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    sqlx::query(
        "insert into sources (id, name, kind) values ('native', 'QED projects', 'submissions')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let mut drafts = Vec::new();
    for n in 0..4 {
        drafts.push(
            sqlx::query_scalar::<_, Uuid>(
                "insert into candidates (source_id, external_id, kind, visibility)
                 values ('native', $1, 'build', 'private') returning id",
            )
            .bind(format!("d{n}"))
            .fetch_one(&pool)
            .await
            .unwrap(),
        );
    }
    let learner: Uuid = sqlx::query_scalar(
        "insert into learners (guest_sha256) values (repeat('a', 64)) returning id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    // Open and abandoned: draft 0 and its reference 1. Settled: draft 2. Draft 3 has no check.
    for (draft, reference, settled) in [(0, Some(1), false), (2, None, true)] {
        sqlx::query(
            "insert into learner_checks (learner_id, course, task, theorem, statement_sha256,
                 candidate_id, reference_id, proof_line, settled_at)
             values ($1, 'c', '1.1.1', 't', repeat('b', 64), $2, $3, 1,
                     case when $4 then now() end)",
        )
        .bind(learner)
        .bind(drafts[draft])
        .bind(reference.map(|r: usize| drafts[r]))
        .bind(settled)
        .execute(&pool)
        .await
        .unwrap();
    }
    let swept = |d: usize| json!({"candidate": drafts[d], "input_generation": 0});
    let add = |kind: &'static str, state: &'static str, priority: i32, payload: Value| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, Uuid>(
                "insert into jobs (kind, state, priority, payload)
                 values ($1, $2, $3, $4) returning id",
            )
            .bind(kind)
            .bind(state)
            .bind(priority)
            .bind(payload)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let course = json!({"candidate": "c1", "via": "native", "course": true});
    let cases = [
        (add("verify", "queued", 300, course.clone()).await, -100),
        (
            add(
                "verify",
                "queued",
                300,
                json!({"candidate": "c2", "via": "native", "course": true, "refreshed": true}),
            )
            .await,
            -100,
        ),
        (
            add(
                "verify",
                "queued",
                100,
                json!({"candidate": "c3", "via": "native"}),
            )
            .await,
            -100,
        ),
        (add("verify", "running", 300, course.clone()).await, 300),
        (add("verify", "done", 300, course.clone()).await, 300),
        (
            add(
                "verify",
                "queued",
                200,
                json!({"candidate": "c3", "input_generation": 1, "environment": "e"}),
            )
            .await,
            200,
        ),
        (
            add(
                "verify",
                "queued",
                150,
                json!({"candidate": "c1", "input_generation": 0}),
            )
            .await,
            150,
        ),
        (
            add(
                "verify",
                "queued",
                120,
                json!({"candidate": "c4", "via": "verification-batch"}),
            )
            .await,
            120,
        ),
        (
            add("sweep", "queued", 300, json!({"reason": "faults"})).await,
            300,
        ),
        (add("verify", "queued", 150, swept(0)).await, 150),
        (add("verify", "queued", 200, swept(1)).await, 200),
        (add("verify", "queued", 150, swept(2)).await, 150),
        (add("verify", "queued", 150, swept(3)).await, 150),
        (add("verify", "running", 150, swept(0)).await, 150),
    ];
    let migration = include_str!("../../../../../migrations/0438_interactive_jobs.sql");
    let moved = sqlx::raw_sql(migration).execute(&pool).await.unwrap();
    assert_eq!(moved.rows_affected(), 3);
    for (id, want) in cases {
        let priority: i32 = sqlx::query_scalar("select priority from jobs where id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(priority, want, "{id}");
    }
    let again = sqlx::raw_sql(migration).execute(&pool).await.unwrap();
    assert_eq!(again.rows_affected(), 0, "the migration is idempotent");
}

/// Site pods of the release before interactive checks queue course checks at 300 and drafts at
/// 100 until the new ones are ready, after migration 0438 ran. The worker moves those to the
/// interactive band; a job past its sender's share, a sweep's job that a resend marked a course
/// job, batch work, and running jobs keep their priority, and a second run changes nothing.
#[tokio::test]
async fn the_worker_raises_drafts_an_earlier_site_queued() {
    let Some(pool) = crate::db::testdb::pool().await else {
        return;
    };
    let add = |state: &'static str, class: &'static str, priority: i32, payload: Value| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, Uuid>(
                "insert into jobs (kind, state, cost_class, priority, payload)
                 values ('verify', $1, $2, $3, $4) returning id",
            )
            .bind(state)
            .bind(class)
            .bind(priority)
            .bind(payload)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let course = json!({"candidate": "c1", "via": "native", "course": true});
    let cases = [
        (add("queued", "S", 300, course.clone()).await, -100),
        (
            add(
                "queued",
                "S",
                100,
                json!({"candidate": "c2", "via": "native"}),
            )
            .await,
            -100,
        ),
        (
            add(
                "queued",
                "S",
                OVERFLOW_PRIORITY,
                json!({"candidate": "c3", "via": "native"}),
            )
            .await,
            OVERFLOW_PRIORITY,
        ),
        (
            add(
                "queued",
                "S",
                200,
                json!({"candidate": "c1", "input_generation": 0, "course": true}),
            )
            .await,
            200,
        ),
        (
            add("queued", "M", 100, json!({"candidate": "c4"})).await,
            100,
        ),
        (add("running", "S", 300, course.clone()).await, 300),
    ];
    assert_eq!(raise_earlier_drafts(&pool).await.unwrap(), 2);
    for (id, want) in cases {
        let priority: i32 = sqlx::query_scalar("select priority from jobs where id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(priority, want, "{id}");
    }
    assert_eq!(raise_earlier_drafts(&pool).await.unwrap(), 0);
}
