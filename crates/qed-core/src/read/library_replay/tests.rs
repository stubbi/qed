//! The replay state the status shows. The database tests need `DATABASE_URL`.

use serde_json::Value;

use super::*;
use crate::db::library_replay::tests::environment;
use crate::db::testdb;
use crate::library_replay::modules_sha256;

#[test]
fn a_short_reason_is_shown_as_it_is() {
    let reason = "kernel:qed-lean4lean: (kernel) declaration type mismatch";
    assert_eq!(public_reason(reason), reason);
    let full = "x".repeat(REASON_CHARS);
    assert_eq!(public_reason(&full), full);
}

#[test]
fn a_long_reason_is_cut_at_its_last_character_with_an_ellipsis() {
    let long = "y".repeat(REASON_CHARS + 1);
    let shown = public_reason(&long);
    assert_eq!(shown.chars().count(), REASON_CHARS);
    assert!(shown.ends_with('…'));
    assert_eq!(shown.trim_end_matches('…'), "y".repeat(REASON_CHARS - 1));
    // Characters, not bytes: a cut never splits one.
    let wide = "é∎".repeat(1000);
    let shown = public_reason(&wide);
    assert_eq!(shown.chars().count(), REASON_CHARS);
    assert!(shown.starts_with("é∎é∎"));
    // The longest reason a row holds (4,000 characters).
    assert_eq!(
        public_reason(&"z".repeat(4000)).chars().count(),
        REASON_CHARS
    );
}

#[test]
fn a_reason_shows_no_url() {
    let staging = "kernel:qed-leanchecker: the step ran, but its outputs could not be copied back: \
        Generic S3 error: Error performing PUT \
        https://user:secret@fsn1.objects.example/qed-staging/run/out.tar?X-Amz-Signature=abc in 1.2s";
    let shown = public_reason(staging);
    assert_eq!(
        shown,
        "kernel:qed-leanchecker: the step ran, but its outputs could not be copied back: \
         Generic S3 error: Error performing PUT <url> in 1.2s"
    );
    for (reason, want) in [
        (
            "could not reach postgres://qed:pw@db.qed.svc:5432/qed.",
            "could not reach <url>",
        ),
        ("two: http://a/b and s3://c/d", "two: <url> and <url>"),
        ("quoted \"git+ssh://h/r\" here", "quoted \"<url>\" here"),
        ("no scheme ://host/x", "no scheme <url>"),
        ("at the end https://", "at the end <url>"),
        (
            "Mathlib.Order.«a://b» faulted",
            "Mathlib.Order.«<url> faulted",
        ),
        (
            "just a name: Mathlib.Topology.Order",
            "just a name: Mathlib.Topology.Order",
        ),
    ] {
        assert_eq!(public_reason(reason), want, "{reason}");
    }
    // URLs go before the cut, so the cut cannot leave part of one.
    let near_cut = format!(
        "{} https://internal.qed.svc.cluster.local/a/very/long/path",
        "x".repeat(REASON_CHARS - 10)
    );
    let shown = public_reason(&near_cut);
    assert!(
        !shown.contains("internal") && !shown.contains("://"),
        "{shown}"
    );
    assert!(shown.chars().count() <= REASON_CHARS);
}

const ENV_A: &str = "v4.33.1-fc-test";
const ENV_B: &str = "v4.30.0-fc-test";

struct Row<'a> {
    image: &'a str,
    kernels: &'a str,
    environment: &'a str,
    root: &'a str,
    state: &'a str,
    attempts: i32,
    interruptions: i32,
    reason: Option<&'a str>,
    started_mins_ago: i32,
    updated_mins_ago: i32,
}

impl<'a> Row<'a> {
    fn new(
        image: &'a str,
        kernels: &'a str,
        root: &'a str,
        state: &'a str,
        started_mins_ago: i32,
        updated_mins_ago: i32,
    ) -> Self {
        Row {
            image,
            kernels,
            environment: ENV_A,
            root,
            state,
            attempts: 1,
            interruptions: 0,
            reason: None,
            started_mins_ago,
            updated_mins_ago,
        }
    }
}

/// A row as the worker leaves it in `state`, with its times set.
async fn insert(pool: &PgPool, r: &Row<'_>) {
    sqlx::query(
        "insert into library_replays
            (image_sha256, kernels_sha256, root, modules_sha256, environment_id, kernel_profile,
             modules, mode, state, attempts, interruptions, run_id, worker, lease_expires_at,
             reason, record_sha256, record, started_at, finished_at, updated_at)
         values ($1, $2, $3, $4, $5, 'v4.33-module-replay+v4.36-advisory', array[$3],
                 'per-module', $6, $7, $8, gen_random_uuid(),
                 case when $6 = 'running' then 'w' end,
                 case when $6 = 'running' then now() + interval '1 hour' end,
                 $9,
                 case when $6 in ('pass', 'fail', 'fault') then repeat('c', 64) end,
                 case when $6 in ('pass', 'fail', 'fault') then '{}'::jsonb end,
                 now() - make_interval(mins => $10),
                 case when $6 in ('pass', 'fail', 'fault')
                      then now() - make_interval(mins => $11) end,
                 now() - make_interval(mins => $11))",
    )
    .bind(r.image)
    .bind(r.kernels)
    .bind(r.root)
    .bind(modules_sha256(&[r.root.to_string()]))
    .bind(r.environment)
    .bind(r.state)
    .bind(r.attempts)
    .bind(r.interruptions)
    .bind(r.reason)
    .bind(r.started_mins_ago)
    .bind(r.updated_mins_ago)
    .execute(pool)
    .await
    .unwrap();
}

async fn seal(pool: &PgPool, environment: &str, image: &str, kernels: &str, set_sha256: &str) {
    sqlx::query(
        "insert into library_replay_sets
            (sha256, image_sha256, kernels_sha256, modules_sha256, environment_id, set)
         values ($1, $2, $3, repeat('d', 64), $4, '{}')",
    )
    .bind(set_sha256)
    .bind(image)
    .bind(kernels)
    .bind(environment)
    .execute(pool)
    .await
    .unwrap();
}

async fn updated_at(pool: &PgPool, root: &str) -> DateTime<Utc> {
    sqlx::query_scalar("select updated_at from library_replays where root = $1")
        .bind(root)
        .fetch_one(pool)
        .await
        .unwrap()
}

fn counts(pairs: &[(&str, i64)]) -> Vec<(String, i64)> {
    pairs.iter().map(|(s, n)| (s.to_string(), *n)).collect()
}

#[tokio::test]
async fn the_status_shows_the_current_key_its_unpassed_roots_and_older_keys() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    assert_eq!(status(&pool).await.unwrap(), vec![]);
    environment(&pool, ENV_A).await;
    environment(&pool, ENV_B).await;
    let (a, b) = ("a".repeat(64), "b".repeat(64));
    let (old, new) = ("1".repeat(64), "2".repeat(64));

    // Image a, an older key: its roots started days ago, but one was updated a minute ago, as a
    // worker under other kernels does when it puts back a root left running. The current key is
    // the one whose newest root started last.
    insert(&pool, &Row::new(&a, &old, "Old.A", "pass", 4400, 4300)).await;
    insert(&pool, &Row::new(&a, &old, "Old.B", "pass", 4390, 4290)).await;
    insert(
        &pool,
        &Row {
            attempts: 3,
            reason: Some("old fault"),
            ..Row::new(&a, &old, "Old.C", "fault", 4320, 1)
        },
    )
    .await;
    seal(&pool, ENV_A, &a, &old, &"e".repeat(64)).await;

    // Image a, the current key: six roots that have not passed, all of which the status shows.
    let long = format!(
        "kernel:qed-lean4lean: the step ran, but its outputs could not be copied back: PUT \
         https://fsn1.objects.example/qed-staging/x failed {}",
        "detail ".repeat(100)
    );
    insert(&pool, &Row::new(&a, &new, "New.Pass", "pass", 60, 50)).await;
    insert(
        &pool,
        &Row {
            attempts: 3,
            interruptions: 2,
            reason: Some(&long),
            ..Row::new(&a, &new, "New.Fault1", "fault", 40, 30)
        },
    )
    .await;
    insert(
        &pool,
        &Row {
            attempts: 0,
            interruptions: 1,
            reason: Some("waiting for room in QED's cluster: no node had room"),
            ..Row::new(&a, &new, "New.Wait", "waiting", 20, 15)
        },
    )
    .await;
    insert(&pool, &Row::new(&a, &new, "New.Run", "running", 10, 2)).await;
    insert(
        &pool,
        &Row {
            reason: Some("kernel:qed-leanchecker: (kernel) declaration type mismatch"),
            ..Row::new(&a, &new, "New.Fail", "fail", 45, 35)
        },
    )
    .await;
    insert(&pool, &Row::new(&a, &new, "New.Fault2", "fault", 50, 40)).await;
    insert(&pool, &Row::new(&a, &new, "New.Fault3", "fault", 55, 45)).await;

    // Image b, of an environment that sorts first: five keys of one root each. The status shows
    // the newest and the three before it; the current one has a sealed set.
    let keys: Vec<String> = (3..8).map(|d| d.to_string().repeat(64)).collect();
    for (i, k) in keys.iter().enumerate() {
        let mins = 100 * (i as i32 + 1);
        let root = format!("B.{i}");
        insert(
            &pool,
            &Row {
                environment: ENV_B,
                ..Row::new(&b, k, &root, "pass", mins, mins - 5)
            },
        )
        .await;
    }
    seal(&pool, ENV_B, &b, &keys[0], &"f".repeat(64)).await;

    let got = status(&pool).await.unwrap();
    assert_eq!(got.len(), 2);

    let first = &got[0];
    assert_eq!(
        (first.environment.as_str(), first.image_sha256.as_str()),
        (ENV_B, b.as_str())
    );
    assert_eq!(first.current.counts.kernels_sha256, keys[0]);
    assert_eq!(first.current.counts.roots, counts(&[("pass", 1)]));
    assert_eq!(first.current.set_sha256, Some("f".repeat(64)));
    assert!(first.current.not_passed.is_empty());
    let older: Vec<&str> = first
        .older
        .iter()
        .map(|k| k.kernels_sha256.as_str())
        .collect();
    assert_eq!(older, [&keys[1], &keys[2], &keys[3]]);
    assert_eq!(first.older[0].updated_at, updated_at(&pool, "B.1").await);

    let second = &got[1];
    assert_eq!(
        (second.environment.as_str(), second.image_sha256.as_str()),
        (ENV_A, a.as_str())
    );
    let current = &second.current;
    assert_eq!(current.counts.kernels_sha256, new);
    assert_eq!(
        current.counts.roots,
        counts(&[
            ("fail", 1),
            ("fault", 3),
            ("pass", 1),
            ("running", 1),
            ("waiting", 1)
        ])
    );
    assert_eq!(
        current.counts.updated_at,
        updated_at(&pool, "New.Run").await
    );
    assert_eq!(current.set_sha256, None, "the set is the older key's");
    let shown: Vec<&str> = current.not_passed.iter().map(|r| r.root.as_str()).collect();
    assert_eq!(
        shown,
        [
            "New.Fail",
            "New.Fault1",
            "New.Fault2",
            "New.Fault3",
            "New.Wait",
            "New.Run"
        ],
        "fails, faults, waits, then running roots"
    );
    let run = &current.not_passed[5];
    assert_eq!(
        (run.state.as_str(), run.attempts, run.reason.as_deref()),
        ("running", 1, None)
    );
    assert_eq!(run.finished_at, None);
    assert_eq!(
        (run.modules, run.split, run.stuck.as_deref()),
        (1, false, None)
    );
    assert_eq!(run.evidence, None);
    let wait = &current.not_passed[4];
    assert_eq!(
        (wait.state.as_str(), wait.attempts, wait.interruptions),
        ("waiting", 0, 1)
    );
    assert_eq!(
        wait.reason.as_deref(),
        Some("waiting for room in QED's cluster: no node had room")
    );
    let fault = &current.not_passed[1];
    assert_eq!(
        (fault.state.as_str(), fault.attempts, fault.interruptions),
        ("fault", 3, 2)
    );
    assert_eq!(fault.evidence, None, "its record has no steps");
    let reason = fault.reason.as_deref().unwrap();
    assert_eq!(reason, public_reason(&long));
    assert_eq!(reason.chars().count(), REASON_CHARS);
    assert!(reason.contains("PUT <url> failed") && !reason.contains("objects.example"));
    assert!(fault.finished_at.is_some_and(|f| f > fault.started_at));
    assert_eq!(fault.updated_at, updated_at(&pool, "New.Fault1").await);
    assert_eq!(
        current.not_passed[0].reason.as_deref(),
        Some("kernel:qed-leanchecker: (kernel) declaration type mismatch")
    );
    assert_eq!((current.plan.as_ref(), current.held_jobs), (None, 0));
    assert_eq!(second.older.len(), 1);
    assert_eq!(second.older[0].kernels_sha256, old);
    assert_eq!(second.older[0].roots, counts(&[("fault", 1), ("pass", 2)]));
    assert_eq!(second.older[0].updated_at, updated_at(&pool, "Old.C").await);
}

/// A root's evidence, a split, the worker's plan with a stuck root, and the jobs held for the
/// replay, as the status shows them: numbers and QED's own step names, no log.
#[tokio::test]
async fn the_status_shows_each_roots_evidence_and_the_workers_plan() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV_A).await;
    let (a, k) = ("a".repeat(64), "2".repeat(64));
    insert(
        &pool,
        &Row::new(&a, &k, "FC.«184»..FC.«246»", "fault", 90, 80),
    )
    .await;
    insert(
        &pool,
        &Row::new(&a, &k, "FC.«184»..FC.«214»", "pass", 70, 60),
    )
    .await;
    insert(
        &pool,
        &Row {
            attempts: 3,
            reason: Some("kernel:lean-4.33.1: the kernel exited with 128, which is no verdict"),
            ..Row::new(&a, &k, "FC.«231»", "fault", 50, 20)
        },
    )
    .await;
    insert(&pool, &Row::new(&a, &k, "FC.«232»", "running", 5, 1)).await;
    let record = serde_json::json!({
    "schema": "qed.library-replay/v3", "attempt": 3, "mode": "shared",
    "memory_bytes": 20u64 << 30, "modules": ["FC.«231»"], "targets": ["FC.«231»"],
    "steps": [
        {"name": "check:library-parts", "verdict": "ok", "outputs": {}},
        {"name": "check:modules", "verdict": "ok", "exit_code": 0, "wall_ms": 9000,
         "peak_memory_bytes": 0, "outputs": {}},
        {"name": "kernel:lean-4.33.1", "verdict": "fault", "exit_code": 128, "signal": null,
         "wall_ms": 300000, "peak_memory_bytes": 0, "reason": "the kernel exited with 128",
         "log": {"sha256": "x"},
         "outputs": {"module_replay_mode": "shared", "kubernetes_timing": {
            "attempts": [{"memory_limit_bytes": 20u64 << 30, "job_exit_code": 128,
                          "job_signal": null, "job_out_of_memory": false,
                          "job_timed_out": false, "container_wall_ms": 290000,
                          "node": "qed-lean-xyz"}],
            "cpu_ms": null, "peak_memory_bytes": null}}},
        {"name": "kernel:lean4lean", "verdict": "ok", "exit_code": 0, "outputs": {}}
    ]});
    sqlx::query("update library_replays set record = $1 where root = 'FC.«231»'")
        .bind(&record)
        .execute(&pool)
        .await
        .unwrap();
    let whole = modules_sha256(&["FC.«184»..FC.«246»".to_string()]);
    sqlx::query(
        "insert into library_replay_splits
            (image_sha256, kernels_sha256, root, modules_sha256, reason)
         values ($1, $2, 'FC.«184»..FC.«246»', $3, 'ran out of memory')",
    )
    .bind(&a)
    .bind(&k)
    .bind(&whole)
    .execute(&pool)
    .await
    .unwrap();
    let one = modules_sha256(&["FC.«231»".to_string()]);
    let why = "faulted on each of its 3 attempts, the last with 20480 MiB; its one module cannot \
               be split";
    let stuck = serde_json::json!([{"root": "FC.«231»", "modules_sha256": one, "why": why}]);
    // The plan the worker wrote while it ran the replay (ADR 0048, decision 10).
    sqlx::query(
        "insert into library_replay_plans
            (image_sha256, kernels_sha256, environment_id, mode, modules_per_root, runs,
             memory_bytes, modules, roots, split, left_roots, stuck, state, started_at,
             progress_at, updated_at)
         values ($1, $2, $3, 'shared', 64, 2, $4, 4000, 71, 1, 1, $5, 'stuck', null, null, now())",
    )
    .bind(&a)
    .bind(&k)
    .bind(ENV_A)
    .bind(vec![10i64 << 30, 16 << 30, 20 << 30])
    .bind(&stuck)
    .execute(&pool)
    .await
    .unwrap();
    // Two verify jobs held for the replay.
    for _ in 0..2 {
        let job: uuid::Uuid = sqlx::query_scalar(
            "insert into jobs (kind, payload) values ('verify', '{}') returning id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query(
            "insert into library_replay_holds (job_id, environment_id, until)
             values ($1, $2, now() + interval '6 hours')",
        )
        .bind(job)
        .bind(ENV_A)
        .execute(&pool)
        .await
        .unwrap();
    }

    let got = status(&pool).await.unwrap();
    let current = &got[0].current;
    let shown: Vec<&str> = current.not_passed.iter().map(|r| r.root.as_str()).collect();
    assert_eq!(
        shown,
        ["FC.«231»", "FC.«232»", "FC.«184»..FC.«246»"],
        "a split root comes last"
    );
    let stuck = &current.not_passed[0];
    assert_eq!(stuck.stuck.as_deref(), Some(why));
    assert!(!stuck.split);
    let e = stuck.evidence.as_ref().expect("evidence");
    assert_eq!(
        (e.attempt, e.mode.as_deref(), e.modules, e.memory_bytes),
        (Some(3), Some("shared"), Some(1), Some(20 << 30))
    );
    let kernel = &e.steps[2];
    assert_eq!(kernel.name, "kernel:lean-4.33.1");
    assert_eq!(
        kernel.resource,
        Some(crate::library_replay::Resource::Exit128)
    );
    assert_eq!(kernel.runs.len(), 1);
    assert_eq!(kernel.runs[0].memory_limit_bytes, 20 << 30);
    assert_eq!(kernel.runs[0].container_wall_ms, Some(290000));
    let shown = serde_json::to_string(&got).unwrap();
    for private in ["qed-lean-xyz", "\"log\"", "\"sha256\":\"x\""] {
        assert!(!shown.contains(private), "{private} in {shown}");
    }
    assert!(current.not_passed[2].split);
    assert_eq!(current.not_passed[2].stuck, None);
    let plan = current.plan.as_ref().expect("the plan");
    assert_eq!(
        (
            plan.state.as_str(),
            plan.runs,
            plan.roots,
            plan.split,
            plan.left
        ),
        ("stuck", 2, 71, 1, 1)
    );
    assert_eq!(plan.memory_bytes, [10 << 30, 16 << 30, 20 << 30]);
    assert_eq!(plan.stuck_count, 1);
    assert_eq!(plan.stuck[0].root, "FC.«231»");
    assert_eq!(current.held_jobs, 2);
}

/// Shared blocks a plan's root node read or found in the cache.
fn blocks(plan: &Value) -> u64 {
    let root = &plan[0]["Plan"];
    root["Shared Hit Blocks"].as_u64().unwrap() + root["Shared Read Blocks"].as_u64().unwrap()
}

/// Whether any node of the plan scans `library_replays` whole.
fn scans_whole_table(node: &Value) -> bool {
    (node["Node Type"] == "Seq Scan" && node["Relation Name"] == "library_replays")
        || node["Plans"]
            .as_array()
            .is_some_and(|plans| plans.iter().any(scans_whole_table))
}

/// Rows of image `a` for keys `k` (started `k` days ago) and roots `r` of each, every 37th a
/// fault.
async fn history(pool: &PgPool, keys: (i32, i32), roots: (i32, i32)) {
    sqlx::query(
        "insert into library_replays
            (image_sha256, kernels_sha256, root, modules_sha256, environment_id, kernel_profile,
             modules, mode, state, attempts, run_id, reason, record_sha256, record, started_at,
             finished_at, updated_at)
         select repeat('a', 64), encode(sha256(convert_to('k' || k, 'UTF8')), 'hex'),
                'Mathlib.Root' || r, encode(sha256(convert_to('m' || r, 'UTF8')), 'hex'), $1,
                'v4.33-module-replay+v4.36-advisory', array['Mathlib.Root' || r], 'per-module',
                s.state, 1, gen_random_uuid(),
                case when s.state = 'fault' then 'kernel:qed-lean4lean: ' || repeat('x', 300) end,
                repeat('c', 64), '{}', t.at, t.at + interval '20 minutes',
                t.at + interval '20 minutes'
         from generate_series($2::int, $3::int) k, generate_series($4::int, $5::int) r,
              lateral (select now() - make_interval(days => k, mins => r) as at) t,
              lateral (select case when r % 37 = 0 then 'fault' else 'pass' end as state) s",
    )
    .bind(ENV_A)
    .bind(keys.0)
    .bind(keys.1)
    .bind(roots.0)
    .bind(roots.1)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("vacuum analyze library_replays")
        .execute(pool)
        .await
        .unwrap();
}

/// What the status shows, the blocks its two reads use, and the pages of `library_replays_status`.
async fn measure(pool: &PgPool) -> (Vec<ImageReplay>, u64, u64, i64) {
    let got = status(pool).await.unwrap();
    let keys: Value = sqlx::query_scalar(&format!(
        "explain (analyze, buffers, format json) {KEYS_SQL}"
    ))
    .bind(1 + OLDER_KEYS)
    .fetch_one(pool)
    .await
    .unwrap();
    let current: Value = sqlx::query_scalar(&format!(
        "explain (analyze, buffers, format json) {CURRENT_SQL}"
    ))
    .bind(vec![got[0].image_sha256.clone()])
    .bind(vec![got[0].current.counts.kernels_sha256.clone()])
    .bind(NOT_PASSED)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(!scans_whole_table(&keys[0]["Plan"]), "{keys:#}");
    assert!(!scans_whole_table(&current[0]["Plan"]), "{current:#}");
    let index: i64 = sqlx::query_scalar(
        "select pg_relation_size('library_replays_status')
                / current_setting('block_size')::bigint",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    (got, blocks(&keys), blocks(&current), index)
}

/// The status endpoint reads the replay on every call, and no row is ever removed. So what it
/// reads must not grow with the rows of keys it does not show: 19,600 rows more under twenty old
/// keys leave its reads as they were, give or take a level of the index per probe, while a scan of
/// the table or of the index would read hundreds of blocks more.
#[tokio::test]
async fn the_status_reads_only_the_newest_keys() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV_A).await;
    // Four keys the status shows, with 200 roots each, and twenty older ones with 20 each.
    history(&pool, (1, 4), (1, 200)).await;
    history(&pool, (10, 29), (1, 20)).await;
    let (before, keys_before, current_before, index_before) = measure(&pool).await;
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].older.len(), 3);
    assert_eq!(before[0].current.not_passed.len(), 5);

    history(&pool, (10, 29), (21, 1000)).await;
    let (after, keys_after, current_after, index_after) = measure(&pool).await;
    eprintln!(
        "library_replays_status: {index_before} then {index_after} pages; the keys read \
         {keys_before} then {keys_after} blocks, the current key {current_before} then \
         {current_after}"
    );
    assert_eq!(after, before, "rows of keys not shown change nothing shown");
    let slack = 60;
    assert!(
        index_after - index_before > 5 * slack,
        "the index must grow well past the slack for this test to mean anything"
    );
    assert!(
        keys_after <= keys_before + slack as u64,
        "the keys read {keys_before} blocks, then {keys_after}"
    );
    assert!(
        current_after <= current_before + 10,
        "the current key read {current_before} blocks, then {current_after}"
    );
}
