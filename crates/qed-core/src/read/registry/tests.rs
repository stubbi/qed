//! What the status reads of the queue, the runs and the workers. The tests need `DATABASE_URL`.

use serde_json::Value;
use uuid::Uuid;

use super::*;
use crate::db::testdb;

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

/// Private runs are counted with public ones, by how they ended, and the last end of any run
/// with a result is shown: a stall cannot hide behind private work.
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
    assert_eq!(
        runs.last_hour,
        RunCounts {
            pass: 2,
            fail: 1,
            fault: 1,
            abandoned: 1
        }
    );
    assert_eq!(
        runs.last_day,
        RunCounts {
            pass: 3,
            fail: 1,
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

/// A worker counts as started when its first claim that still names it falls in the window. One
/// that has run since before the day began is a worker of the day, not a start in it.
#[tokio::test]
async fn worker_starts_count_from_each_worker_s_first_claim() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let none = queue(&pool).await.unwrap();
    assert!(none.workers.is_empty());
    assert_eq!(none.worker_starts, WorkerStarts::default());

    // `old` runs since three days ago; `day` started ten hours ago; `hour` and `now` in the last
    // hour; `gone` claimed nothing in the last day.
    for (worker, state, mins) in [
        ("old", "done", 3 * 24 * 60),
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
    assert_eq!(q.worker_starts.last_day, 3);
    let ago: Vec<i64> = q
        .worker_starts
        .first_seen
        .iter()
        .map(|t| (Utc::now() - *t).num_minutes())
        .collect();
    assert_eq!(ago.len(), 3);
    assert!(
        ago.windows(2).all(|w| w[0] <= w[1]),
        "newest first: {ago:?}"
    );
    assert!(
        (0..=2).contains(&ago[0]) && (44..=46).contains(&ago[1]),
        "{ago:?}"
    );
    assert!((599..=601).contains(&ago[2]), "{ago:?}");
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
    let last_image = LAST_IMAGE_SQL.replace("$1::text[]", "array['v4.33.1-fc-test']::text[]");
    for sql in [RUNS_SQL, &last_image] {
        let plan: Value = sqlx::query_scalar(&format!("explain (format json) {sql}"))
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(!scans_runs(&plan[0]["Plan"]), "{plan:#}");
    }
    let runs = queue(&pool).await.unwrap().runs;
    assert_eq!((runs.last_hour.pass, runs.last_day.pass), (1, 3));
}

const PINNED: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const RETIRED: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const REPLAYING: &str = "3333333333333333333333333333333333333333333333333333333333333333";

/// A run in `env` that ended `mins_ago` minutes ago, whose attestation mounts `digest`.
async fn run_mounting(pool: &PgPool, env: &str, digest: &str, mins_ago: i32) {
    sqlx::query(
        "insert into environments (id, toolchain) values ($1, 'test') on conflict do nothing",
    )
    .bind(env)
    .execute(pool)
    .await
    .unwrap();
    let attestation = serde_json::json!({"environment": {"id": env, "images": {
        "environment": format!("ghcr.io/stubbi/qed-env@sha256:{digest}"),
        "verify": format!("ghcr.io/stubbi/qed-verify@sha256:{}", "f".repeat(64)),
    }}});
    let verification: Uuid = sqlx::query_scalar(
        "insert into verifications (verifier_version, started_at, finished_at, result, attestation,
                                    attestation_sha256, environment_id)
         values ('fixture', now(), now(), 'fault', $1, $2, $3) returning id",
    )
    .bind(attestation)
    .bind(format!("{:064x}", Uuid::new_v4().as_u128()))
    .bind(env)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into runs (id, kind, visibility, state, result, environment_id, verification_id,
                           started_at, finished_at)
         values ($1, 'pair', 'private', 'finished', 'fault', $2, $3, now() - interval '3 days',
                 now() - make_interval(mins => $4))",
    )
    .bind(Uuid::new_v4())
    .bind(env)
    .bind(verification)
    .bind(mins_ago)
    .execute(pool)
    .await
    .unwrap();
}

/// Each environment's image comes from its last run of the last day, and held jobs count by
/// environment.
#[tokio::test]
async fn the_image_in_use_is_the_one_the_last_run_mounted() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    // fc-a: the pin moved from RETIRED to PINNED an hour ago. fc-b: only a run two days ago.
    run_mounting(&pool, "v4.33.1-fc-a", RETIRED, 120).await;
    run_mounting(&pool, "v4.33.1-fc-a", PINNED, 30).await;
    run_mounting(&pool, "v4.33.1-fc-b", RETIRED, 2 * 24 * 60).await;
    let held = verify_job(&pool, "M", 300, 60).await;
    let delayed = verify_job(&pool, "M", 5, 60).await;
    for (job, until) in [
        (held, "j.run_after"),
        (delayed, "j.run_after + interval '1 hour'"),
    ] {
        sqlx::query(&format!(
            "insert into library_replay_holds (job_id, environment_id, until)
             select j.id, 'v4.33.1-fc-c', {until} from jobs j where j.id = $1"
        ))
        .bind(job)
        .execute(&pool)
        .await
        .unwrap();
    }
    let environments = ["v4.33.1-fc-a", "v4.33.1-fc-b", "v4.33.1-fc-c"].map(String::from);
    let used = replay_use(&pool, &environments).await.unwrap();
    assert_eq!(
        used.last_image,
        HashMap::from([("v4.33.1-fc-a".to_string(), PINNED.to_string())])
    );
    assert_eq!(used.held, HashMap::from([("v4.33.1-fc-c".to_string(), 1)]));
}

/// The status lists every image with replay rows. The worker uses the one its environment's runs
/// mount, and while jobs are held, the one whose replay moves; an image it pinned once is history.
#[test]
fn an_image_the_worker_pinned_once_is_not_in_use() {
    let at = |mins: i64| DateTime::<Utc>::UNIX_EPOCH + chrono::Duration::minutes(mins);
    let listed = |environment, image_sha256, updated_at| ListedReplay {
        environment,
        image_sha256,
        updated_at,
    };
    let used = ReplayUse {
        last_image: HashMap::from([("fc-a".to_string(), PINNED.to_string())]),
        held: HashMap::from([("fc-c".to_string(), 12)]),
    };
    let replays = [
        // fc-a: runs mount PINNED; RETIRED's stuck root changed later, and is history.
        listed("fc-a", RETIRED, at(500)),
        listed("fc-a", PINNED, at(100)),
        // fc-b: no run in the last day and no held job.
        listed("fc-b", RETIRED, at(900)),
        // fc-c: jobs are held for the replay whose roots move.
        listed("fc-c", RETIRED, at(100)),
        listed("fc-c", REPLAYING, at(800)),
    ];
    assert_eq!(used.in_use(&replays), [false, true, false, false, true]);
    assert_eq!(ReplayUse::default().in_use(&replays), [false; 5]);
}
