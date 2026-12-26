//! What the status reads of the queue, the runs and the workers. The tests need `DATABASE_URL`.

use serde_json::Value;
use uuid::Uuid;

use super::*;
use crate::db::testdb;

/// A run recorded before `kind` was added still has a public page and counts on the status page.
/// Checks of submitted exports do neither, even if public.
#[tokio::test]
async fn public_verifications_include_older_runs_but_exclude_export_checks() {
    let Some(pool) = testdb::pool().await else {
        return;
    };
    let (old, export) = (Uuid::new_v4(), Uuid::new_v4());
    let finished: DateTime<Utc> = sqlx::query_scalar(
        "insert into verifications (id, kind, verifier_version, started_at, finished_at, result,
                                    attestation, attestation_sha256)
         values ($1, null, 'test', now() - interval '2 min', now() - interval '1 min', 'pass',
                 '{}', 'old')
         returning finished_at",
    )
    .bind(old)
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into verifications (id, kind, verifier_version, started_at, finished_at, result,
                                    attestation, attestation_sha256)
         values ($1, 'export', 'test', now(), now(), 'pass', '{}', 'export')",
    )
    .bind(export)
    .execute(&pool)
    .await
    .unwrap();

    use crate::read::verifications::get;
    assert!(get(&pool, old).await.unwrap().is_some());
    assert!(get(&pool, export).await.unwrap().is_none());
    let status = queue(&pool).await.unwrap();
    assert_eq!(status.last_verification, Some(finished));
    assert_eq!(status.verifications_last_day, 1);
}

/// A run that ended `mins_ago` minutes ago in `state` with `result`, or runs now when `mins_ago`
/// is `None`.
async fn run(
    pool: &PgPool,
    visibility: &str,
    state: &str,
    result: Option<&str>,
    mins_ago: Option<i32>,
) {
    sqlx::query(
        "insert into runs (id, kind, visibility, state, result, started_at, finished_at)
         values ($1, 'pair', $2, $3, $4, now() - interval '3 days',
                 now() - make_interval(mins => $5))",
    )
    .bind(Uuid::new_v4())
    .bind(visibility)
    .bind(state)
    .bind(result)
    .bind(mins_ago)
    .execute(pool)
    .await
    .unwrap();
}

/// Private runs are counted with public ones as ended, faulted or abandoned, and the last end of
/// any run with a result is shown: a stall cannot hide behind private work. Only public runs are
/// counted by verdict.
#[tokio::test]
async fn runs_of_every_visibility_are_counted_by_how_they_ended() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let empty = queue(&pool).await.unwrap();
    assert_eq!(empty.runs, Runs::default());

    for (visibility, state, result, mins) in [
        ("private", "finished", Some("pass"), Some(5)),
        ("private", "finished", Some("pass"), Some(50)),
        ("public", "finished", Some("fail"), Some(30)),
        ("private", "finished", Some("fault"), Some(59)),
        ("private", "abandoned", None, Some(10)),
        ("public", "finished", Some("pass"), Some(61)),
        ("private", "finished", Some("fault"), Some(23 * 60)),
        ("private", "abandoned", None, Some(20 * 60)),
        ("public", "finished", Some("pass"), Some(25 * 60)),
        ("private", "abandoned", None, Some(26 * 60)),
        ("private", "running", None, None),
        ("public", "running", None, None),
    ] {
        run(&pool, visibility, state, result, mins).await;
    }
    let runs = queue(&pool).await.unwrap().runs;
    // Private passes are counted as ended runs, never as passes.
    assert_eq!(
        runs.last_hour,
        RunCounts {
            ended: 4,
            public_pass: 0,
            public_fail: 1,
            fault: 1,
            abandoned: 1
        }
    );
    assert_eq!(
        runs.last_day,
        RunCounts {
            ended: 6,
            public_pass: 1,
            public_fail: 1,
            fault: 2,
            abandoned: 2
        }
    );
    assert_eq!(runs.running, 2);
    let newest: DateTime<Utc> = sqlx::query_scalar(
        "select finished_at from runs where state = 'finished' and visibility = 'private'
         order by finished_at desc limit 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        runs.last_finished_at,
        Some(newest),
        "a private run is the last one"
    );

    // An abandoned run is not the last run that ended with a result.
    run(&pool, "public", "abandoned", None, Some(1)).await;
    assert_eq!(
        queue(&pool).await.unwrap().runs.last_finished_at,
        Some(newest)
    );
}

/// A queued verify job of `class`, due `due_mins` from now (negative: in the past), created
/// `created_mins_ago` minutes ago.
async fn verify_job(pool: &PgPool, class: &str, due_mins: i32, created_mins_ago: i32) -> Uuid {
    sqlx::query_scalar(
        "insert into jobs (kind, state, cost_class, run_after, created_at)
         values ('verify', 'queued', $1, now() + make_interval(mins => $2),
                 now() - make_interval(mins => $3))
         returning id",
    )
    .bind(class)
    .bind(due_mins)
    .bind(created_mins_ago)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Ready, held and delayed verify jobs are told apart per class, and the oldest ready job of a
/// class counts from when it became due, never from a future `run_after`.
#[tokio::test]
async fn queued_verify_jobs_are_ready_held_or_delayed() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    assert!(queue(&pool).await.unwrap().verify.is_empty());

    // M: two ready (one due 40 minutes ago, created two hours ago; one created after it was due),
    // one held by the replay, one whose hold no longer applies, one in backoff.
    verify_job(&pool, "M", -40, 120).await;
    verify_job(&pool, "M", -90, 10).await;
    let held = verify_job(&pool, "M", 300, 60).await;
    let rescheduled = verify_job(&pool, "M", 5, 60).await;
    verify_job(&pool, "M", 2, 5).await;
    for (job, until) in [
        (held, "j.run_after"),
        (rescheduled, "j.run_after + interval '1 hour'"),
    ] {
        sqlx::query(&format!(
            "insert into library_replay_holds (job_id, environment_id, until)
             select j.id, 'v4.33.1-fc-test', {until} from jobs j where j.id = $1"
        ))
        .bind(job)
        .execute(&pool)
        .await
        .unwrap();
    }
    // S: one held job, nothing ready. XL: one ready job.
    let s_held = verify_job(&pool, "S", 300, 1).await;
    sqlx::query(
        "insert into library_replay_holds (job_id, environment_id, until)
         select id, 'v4.33.1-fc-test', run_after from jobs where id = $1",
    )
    .bind(s_held)
    .execute(&pool)
    .await
    .unwrap();
    verify_job(&pool, "XL", -600, 700).await;
    // Neither another kind nor a verify job in another state is counted.
    sqlx::query(
        "insert into jobs (kind, state, cost_class, run_after) values
            ('sweep', 'queued', 'M', now() - interval '1 day'),
            ('verify', 'running', 'M', now() - interval '1 day'),
            ('verify', 'done', 'M', now() - interval '1 day'),
            ('verify', 'failed', 'L', now() - interval '1 day')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let verify = queue(&pool).await.unwrap().verify;
    let shape: Vec<(&str, i64, i64, i64)> = verify
        .iter()
        .map(|c| (c.cost_class.as_str(), c.ready, c.held, c.delayed))
        .collect();
    assert_eq!(
        shape,
        [("M", 2, 1, 2), ("S", 0, 1, 0), ("XL", 1, 0, 0)],
        "{verify:#?}"
    );
    let since = |class: &str| {
        verify
            .iter()
            .find(|c| c.cost_class == class)
            .and_then(|c| c.oldest_ready_since)
    };
    let mins_ago = |t: DateTime<Utc>| (Utc::now() - t).num_minutes();
    let m = since("M").expect("M has ready jobs");
    assert!((39..=41).contains(&mins_ago(m)), "{m}");
    assert_eq!(since("S"), None, "S has nothing ready");
    let xl = since("XL").expect("XL has a ready job");
    assert!((599..=601).contains(&mins_ago(xl)), "{xl}");
}

/// Only verify jobs below priority zero that are due count as interactive, and beside 100,000 queued
/// batch jobs the count reads them alone.
#[tokio::test]
async fn ready_interactive_jobs_are_counted_without_the_batch_backlog() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    assert_eq!(
        queue(&pool).await.unwrap().interactive,
        InteractiveReady::default()
    );
    sqlx::query(
        "insert into jobs (kind, state, cost_class, priority, run_after, created_at)
         select 'verify', 'queued', 'S', 100, now() - interval '1 day', now() - interval '1 day'
         from generate_series(1, 100000)",
    )
    .execute(&pool)
    .await
    .unwrap();
    // Two are due, one of them past its sender's share. The others are due later, run, have ended,
    // are batch work or are of another kind.
    sqlx::query(
        "insert into jobs (kind, state, cost_class, priority, run_after, created_at)
         select kind, state, 'S', priority, now() + make_interval(mins => due),
                now() - interval '2 hours'
         from (values ('verify', 'queued', -100, -10), ('verify', 'queued', -50, -40),
                      ('verify', 'queued', -100, 5), ('verify', 'running', -100, -90),
                      ('verify', 'done', -100, -90), ('verify', 'queued', 0, -90),
                      ('export_check', 'queued', -100, -90)) j (kind, state, priority, due)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("analyze jobs").execute(&pool).await.unwrap();

    let interactive = queue(&pool).await.unwrap().interactive;
    assert_eq!(interactive.ready, 2);
    let oldest = (Utc::now() - interactive.oldest_ready_since.unwrap()).num_minutes();
    assert!((39..=41).contains(&oldest), "{oldest}");

    let plan: Value = sqlx::query_scalar(&format!(
        "explain (analyze, buffers, format json) {INTERACTIVE_SQL}"
    ))
    .fetch_one(&pool)
    .await
    .unwrap();
    let root = &plan[0]["Plan"];
    let blocks =
        root["Shared Hit Blocks"].as_u64().unwrap() + root["Shared Read Blocks"].as_u64().unwrap();
    assert!(blocks < 100, "{blocks} blocks: {plan:#}");
}

/// A job claimed by `worker` `mins_ago` minutes ago, in `state`.
async fn claimed(pool: &PgPool, worker: Option<&str>, state: &str, mins_ago: i32) {
    sqlx::query(
        "insert into jobs (kind, state, cost_class, locked_by, locked_at)
         values ('verify', $1, 'M', $2, now() - make_interval(mins => $3))",
    )
    .bind(state)
    .bind(worker)
    .bind(mins_ago)
    .execute(pool)
    .await
    .unwrap();
}

/// A worker counts as started at its first claim in the last day that still names it. Only the last
/// day's claims are read, so one that has run since before the day counts from its first claim of
/// the day: a start in the day, not in the hour.
#[tokio::test]
async fn worker_starts_count_from_each_worker_s_first_claim() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let none = queue(&pool).await.unwrap();
    assert!(none.workers.is_empty());
    assert_eq!(none.worker_starts, WorkerStarts::default());

    // `old` runs since three days ago and first claimed in the day 23 hours ago; `day` started ten
    // hours ago; `hour` and `now` in the last hour; `gone` claimed nothing in the last day.
    for (worker, state, mins) in [
        ("old", "done", 3 * 24 * 60),
        ("old", "done", 23 * 60),
        ("old", "running", 2),
        ("day", "done", 10 * 60),
        ("day", "done", 9 * 60),
        ("hour", "done", 45),
        ("now", "running", 1),
        ("gone", "done", 2 * 24 * 60),
    ] {
        claimed(&pool, Some(worker), state, mins).await;
    }
    claimed(&pool, None, "queued", 1).await;

    let q = queue(&pool).await.unwrap();
    let names: Vec<&str> = q.workers.iter().map(|(w, _)| w.as_str()).collect();
    assert_eq!(names, ["now", "old", "hour", "day"], "last claim first");
    assert_eq!(q.worker_starts.last_hour, 2);
    assert_eq!(q.worker_starts.last_day, 4);
    let ago: Vec<i64> = q
        .worker_starts
        .first_seen
        .iter()
        .map(|t| (Utc::now() - *t).num_minutes())
        .collect();
    assert_eq!(ago.len(), 4);
    assert!(
        ago.windows(2).all(|w| w[0] <= w[1]),
        "newest first: {ago:?}"
    );
    assert!(
        (0..=2).contains(&ago[0]) && (44..=46).contains(&ago[1]),
        "{ago:?}"
    );
    assert!((599..=601).contains(&ago[2]), "{ago:?}");
    assert!((23 * 60 - 1..=23 * 60 + 1).contains(&ago[3]), "{ago:?}");
}

/// The list of workers keeps its limit of 20, and the starts list stops at
/// [`WORKER_STARTS_SHOWN`] while the counts stay exact.
#[tokio::test]
async fn the_worker_lists_are_bounded_and_the_counts_are_not() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let n = WORKER_STARTS_SHOWN as i32 + 5;
    sqlx::query(
        "insert into jobs (kind, state, cost_class, locked_by, locked_at)
         select 'verify', 'done', 'M', 'w' || i, now() - make_interval(mins => i * 5)
         from generate_series(1, $1) i",
    )
    .bind(n)
    .execute(&pool)
    .await
    .unwrap();
    let q = queue(&pool).await.unwrap();
    assert_eq!(q.workers.len(), 20);
    assert_eq!(q.worker_starts.last_hour, 11);
    assert_eq!(q.worker_starts.last_day, i64::from(n));
    assert_eq!(q.worker_starts.first_seen.len(), WORKER_STARTS_SHOWN);
}

/// Whether any node of the plan scans `runs` whole.
fn scans_runs(node: &Value) -> bool {
    (node["Node Type"] == "Seq Scan" && node["Relation Name"] == "runs")
        || node["Plans"]
            .as_array()
            .is_some_and(|plans| plans.iter().any(scans_runs))
}

/// The status reads the runs on every call, and `runs` keeps every run. So the counts read the
/// last day through `runs_finished`, never the whole table.
#[tokio::test]
async fn the_run_counts_read_only_the_last_day() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    sqlx::query(
        "insert into runs (id, kind, visibility, state, result, started_at, finished_at)
         select gen_random_uuid(), 'pair', 'private',
                case when i % 10 = 0 then 'abandoned' else 'finished' end,
                case when i % 10 = 0 then null when i % 7 = 0 then 'fault' else 'pass' end,
                now() - make_interval(days => 2, mins => i),
                now() - make_interval(days => 2, mins => i) + interval '20 minutes'
         from generate_series(1, 30000) i",
    )
    .execute(&pool)
    .await
    .unwrap();
    for mins in [5, 90, 300] {
        run(&pool, "public", "finished", Some("pass"), Some(mins)).await;
    }
    sqlx::query("vacuum analyze runs")
        .execute(&pool)
        .await
        .unwrap();
    let plan: Value = sqlx::query_scalar(&format!("explain (format json) {RUNS_SQL}"))
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(!scans_runs(&plan[0]["Plan"]), "{plan:#}");
    let runs = queue(&pool).await.unwrap().runs;
    assert_eq!(
        (runs.last_hour.public_pass, runs.last_day.public_pass),
        (1, 3)
    );
}
