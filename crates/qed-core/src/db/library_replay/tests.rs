//! The replay rows and sets against Postgres. Needs `DATABASE_URL`.

use std::collections::BTreeMap;

use super::*;
use crate::db::testdb;
use crate::library_replay::{LibraryReplaySet, SET_SCHEMA, modules_sha256};

const ENV: &str = "v4.33.1-fc-test";

fn image() -> String {
    format!("ghcr.io/stubbi/qed-env@sha256:{}", "a".repeat(64))
}

fn image_sha() -> String {
    "a".repeat(64)
}

fn kernels_sha() -> String {
    "b".repeat(64)
}

pub(crate) async fn environment(pool: &PgPool, id: &str) {
    let packages = serde_json::json!({"mathlib": "0".repeat(40)});
    let none = serde_json::json!([]);
    crate::db::registry::upsert_environment(
        pool,
        &crate::db::registry::EnvironmentRow {
            id,
            toolchain: "leanprover/lean4:v4.33.1",
            packages: &packages,
            image_digest: None,
            kernels: &none,
            kernel_profile: "v4.33-module-replay+v4.36-advisory",
            reference_sha256: "r",
        },
    )
    .await
    .unwrap();
}

struct Planned {
    root: String,
    modules: Vec<String>,
    modules_sha256: String,
    image: String,
    kernels: String,
}

impl Planned {
    fn new(root: &str, modules: &[&str]) -> Planned {
        let modules: Vec<String> = modules.iter().map(|m| m.to_string()).collect();
        Planned {
            root: root.into(),
            modules_sha256: modules_sha256(&modules),
            modules,
            image: image_sha(),
            kernels: kernels_sha(),
        }
    }

    fn row(&self) -> Root<'_> {
        Root {
            image_sha256: &self.image,
            kernels_sha256: &self.kernels,
            root: &self.root,
            modules_sha256: &self.modules_sha256,
            environment_id: ENV,
            kernel_profile: "v4.33-module-replay+v4.36-advisory",
            modules: &self.modules,
            mode: "per-module",
        }
    }
}

/// The attempt a claim runs, which is what most tests read of it.
async fn claim(
    pool: &PgPool,
    root: &Root<'_>,
    run: Uuid,
    worker: &str,
    lease_secs: i64,
) -> anyhow::Result<Option<i32>> {
    Ok(super::claim(pool, root, run, worker, lease_secs, 0)
        .await?
        .map(|c| c.attempt))
}

fn record(root: &str, result: &str) -> (String, Value) {
    let v = serde_json::json!({"schema": crate::library_replay::RECORD_SCHEMA, "root": root,
        "result": result});
    (crate::canonical::sha256_of(&v).unwrap(), v)
}

async fn run_after_now(pool: &PgPool) {
    // The trigger lets a fault or a wait change; only pass and fail rows are final.
    sqlx::query("update library_replays set run_after = now() where state in ('fault', 'waiting')")
        .execute(pool)
        .await
        .unwrap();
}

fn template(modules: &[String]) -> LibraryReplaySet {
    LibraryReplaySet {
        schema: SET_SCHEMA.into(),
        environment: ENV.into(),
        image: image(),
        kernel_profile: "v4.33-module-replay+v4.36-advisory".into(),
        kernels_sha256: kernels_sha(),
        kernels: BTreeMap::from([("lean-4.33.1".to_string(), "c".repeat(64))]),
        modules: modules.len() as u64,
        modules_sha256: modules_sha256(modules),
        records: vec![],
    }
}

#[tokio::test]
async fn a_root_runs_once_and_its_verdict_is_final() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV).await;
    let a = Planned::new("A", &["A", "A.B"]);
    let run = Uuid::new_v4();
    assert_eq!(
        claim(&pool, &a.row(), run, "w1", 60).await.unwrap(),
        Some(1)
    );
    // Running under a live lease: nobody else takes it, and neither does the same worker again.
    assert_eq!(
        claim(&pool, &a.row(), Uuid::new_v4(), "w2", 60)
            .await
            .unwrap(),
        None
    );
    assert!(heartbeat(&pool, run, "w1", 60).await.unwrap());
    assert!(!heartbeat(&pool, run, "w2", 60).await.unwrap());
    let (sha, rec) = record("A", "pass");
    // Only the lease holder writes the verdict.
    assert!(
        !finish(&pool, run, "w2", "pass", "", &sha, &rec)
            .await
            .unwrap()
    );
    assert!(
        !finish(&pool, Uuid::new_v4(), "w1", "pass", "", &sha, &rec)
            .await
            .unwrap()
    );
    assert!(
        finish(&pool, run, "w1", "pass", "", &sha, &rec)
            .await
            .unwrap()
    );
    // Idempotent per key: a pass is not run again.
    assert_eq!(
        claim(&pool, &a.row(), Uuid::new_v4(), "w1", 60)
            .await
            .unwrap(),
        None
    );
    let changed = sqlx::query("update library_replays set state = 'fault' where root = 'A'")
        .execute(&pool)
        .await;
    assert!(changed.is_err(), "a pass is final");
    let removed = sqlx::query("delete from library_replays where root = 'A'")
        .execute(&pool)
        .await;
    assert!(removed.is_err(), "a pass is never removed");
    // The same name over other modules is another root.
    let other = Planned::new("A", &["A"]);
    assert_eq!(
        claim(&pool, &other.row(), Uuid::new_v4(), "w1", 60)
            .await
            .unwrap(),
        Some(1)
    );
    assert!(
        finish(&pool, run, "w1", "skipped", "", &sha, &rec)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_fault_is_tried_again_a_bounded_number_of_times_and_a_wait_is_free() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV).await;
    let a = Planned::new("A", &["A"]);
    let first = Uuid::new_v4();
    assert_eq!(
        claim(&pool, &a.row(), first, "w", 60).await.unwrap(),
        Some(1)
    );
    // No room: put back without using the attempt, and not claimable before its time.
    assert!(put_back(&pool, first, "w", "no room", 300).await.unwrap());
    assert_eq!(
        claim(&pool, &a.row(), Uuid::new_v4(), "w", 60)
            .await
            .unwrap(),
        None
    );
    run_after_now(&pool).await;
    let mut run = Uuid::new_v4();
    assert_eq!(claim(&pool, &a.row(), run, "w", 60).await.unwrap(), Some(1));
    for attempt in 1..=MAX_ATTEMPTS {
        let (sha, rec) = record("A", "fault");
        assert!(
            finish(&pool, run, "w", "fault", "time limit", &sha, &rec)
                .await
                .unwrap()
        );
        // A fault waits for its backoff.
        assert_eq!(
            claim(&pool, &a.row(), Uuid::new_v4(), "w", 60)
                .await
                .unwrap(),
            None
        );
        run_after_now(&pool).await;
        run = Uuid::new_v4();
        let next = claim(&pool, &a.row(), run, "w", 60).await.unwrap();
        if attempt < MAX_ATTEMPTS {
            assert_eq!(next, Some(attempt + 1));
        } else {
            assert_eq!(next, None, "the fault stays after {MAX_ATTEMPTS} attempts");
        }
    }
    let rows = roots(&pool, &image_sha(), &kernels_sha()).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome.state, "fault");
    assert!(!rows[0].claimable);
    let previous: Option<String> =
        sqlx::query_scalar("select previous_record_sha256 from library_replays")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        previous.is_some(),
        "the fault before the last is kept by its digest"
    );
}

/// A worker that stops while a root runs leaves no record: its run says nothing about the root.
/// The next worker takes the root over on the same attempt, however often that happens in a row.
#[tokio::test]
async fn a_worker_that_stops_uses_no_attempt_of_its_root() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV).await;
    let a = Planned::new("A", &["A"]);
    let expire = "update library_replays set lease_expires_at = now() - interval '1 second'
                  where state = 'running'";
    let mut run = Uuid::new_v4();
    assert_eq!(
        claim(&pool, &a.row(), run, "w0", 60).await.unwrap(),
        Some(1)
    );
    for restart in 1..=MAX_ATTEMPTS {
        sqlx::query(expire).execute(&pool).await.unwrap();
        run = Uuid::new_v4();
        let worker = format!("w{restart}");
        assert_eq!(
            claim(&pool, &a.row(), run, &worker, 60).await.unwrap(),
            Some(1),
            "restart {restart} takes the root over on its first attempt"
        );
    }
    assert_eq!(
        end_abandoned(&pool, &image_sha(), &kernels_sha())
            .await
            .unwrap(),
        0
    );
    let (sha, rec) = record("A", "pass");
    let worker = format!("w{MAX_ATTEMPTS}");
    assert!(
        finish(&pool, run, &worker, "pass", "", &sha, &rec)
            .await
            .unwrap()
    );
    let (state, attempts): (String, i32) =
        sqlx::query_as("select state, attempts from library_replays")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((state.as_str(), attempts), ("pass", 1));
}

#[tokio::test]
async fn a_root_whose_worker_stopped_is_taken_over_and_ends() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV).await;
    let a = Planned::new("A", &["A"]);
    let dead = Uuid::new_v4();
    assert_eq!(
        claim(&pool, &a.row(), dead, "w1", 60).await.unwrap(),
        Some(1)
    );
    let expire = "update library_replays set lease_expires_at = now() - interval '1 second'
                  where state = 'running'";
    sqlx::query(expire).execute(&pool).await.unwrap();
    let running: Vec<String> = sqlx::query_scalar(crate::db::runs::RUNNING_SQL)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(
        running,
        [dead.to_string()],
        "the reaper keeps a running root's run"
    );
    let live = Uuid::new_v4();
    assert_eq!(
        claim(&pool, &a.row(), live, "w2", 60).await.unwrap(),
        Some(1)
    );
    let (sha, rec) = record("A", "pass");
    assert!(
        !finish(&pool, dead, "w1", "pass", "", &sha, &rec)
            .await
            .unwrap()
    );
    // Every worker stops. Once the root's interruptions are used, each takeover uses an attempt,
    // and a stop on the last attempt ends the root as a fault instead of running it forever.
    for takeover in 2..MAX_INTERRUPTIONS + MAX_ATTEMPTS {
        sqlx::query(expire).execute(&pool).await.unwrap();
        let rows = roots(&pool, &image_sha(), &kernels_sha()).await.unwrap();
        assert!(rows[0].claimable, "takeover {takeover}");
        let attempt = (takeover - MAX_INTERRUPTIONS).max(0) + 1;
        assert_eq!(
            claim(
                &pool,
                &a.row(),
                Uuid::new_v4(),
                &format!("w{}", takeover + 1),
                60
            )
            .await
            .unwrap(),
            Some(attempt),
            "takeover {takeover}"
        );
    }
    sqlx::query(expire).execute(&pool).await.unwrap();
    let rows = roots(&pool, &image_sha(), &kernels_sha()).await.unwrap();
    assert_eq!(
        (rows[0].attempts, rows[0].interruptions, rows[0].claimable),
        (MAX_ATTEMPTS, MAX_INTERRUPTIONS + MAX_ATTEMPTS - 1, false)
    );
    assert_eq!(
        claim(&pool, &a.row(), Uuid::new_v4(), "w-last", 60)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        end_abandoned(&pool, &image_sha(), &kernels_sha())
            .await
            .unwrap(),
        1
    );
    let rows = roots(&pool, &image_sha(), &kernels_sha()).await.unwrap();
    assert_eq!(rows[0].outcome.state, "fault");
    let reason: String = sqlx::query_scalar("select reason from library_replays")
        .fetch_one(&pool)
        .await
        .unwrap();
    let runs = MAX_INTERRUPTIONS + MAX_ATTEMPTS;
    assert!(
        reason.starts_with(&format!(
            "the root's run was cut off without a record {runs} times"
        )),
        "{reason}"
    );
    assert!(
        sqlx::query_scalar::<_, String>(crate::db::runs::RUNNING_SQL)
            .fetch_all(&pool)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_set_is_sealed_only_over_every_module_and_no_failure() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV).await;
    let modules: Vec<String> = ["A", "A.B", "C"].iter().map(|m| m.to_string()).collect();
    let t = template(&modules);
    let a = Planned::new("A", &["A", "A.B"]);
    let c = Planned::new("C", &["C"]);
    for p in [&a, &c] {
        let run = Uuid::new_v4();
        claim(&pool, &p.row(), run, "w", 60).await.unwrap().unwrap();
        if p.root == "C" {
            assert!(
                seal(&pool, &t, &image_sha(), &modules)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        let (sha, rec) = record(&p.root, "pass");
        assert!(
            finish(&pool, run, "w", "pass", "", &sha, &rec)
                .await
                .unwrap()
        );
    }
    let sealed = seal(&pool, &t, &image_sha(), &modules)
        .await
        .unwrap()
        .unwrap();
    assert!(sealed.first, "this call sealed the set");
    let set = sealed.set;
    assert_eq!(set.records.len(), 2);
    let again = seal(&pool, &t, &image_sha(), &modules)
        .await
        .unwrap()
        .unwrap();
    assert!(!again.first, "the set was sealed before");
    assert_eq!(again.set.sha256().unwrap(), set.sha256().unwrap());
    let sets: i64 = sqlx::query_scalar("select count(*) from library_replay_sets")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sets, 1);
    let current = current_set(&pool, &image_sha(), &kernels_sha(), &t.modules_sha256)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current, set);
    let r = set.reference().unwrap();
    assert!(set_holds(&pool, &r).await.unwrap());
    // A reference that differs from the stored set in any field does not hold.
    let mut other = r.clone();
    other.kernels.insert("lean-4.33.1".into(), "d".repeat(64));
    assert!(!set_holds(&pool, &other).await.unwrap());
    let mut unknown = r.clone();
    unknown.set_sha256 = "f".repeat(64);
    assert!(!set_holds(&pool, &unknown).await.unwrap());
    // A template for another image is refused.
    let mut wrong = t.clone();
    wrong.modules += 1;
    assert!(seal(&pool, &wrong, &image_sha(), &modules).await.is_err());
    // A failed root of the same replay takes the set back.
    let z = Planned::new("Z", &["Z"]);
    let run = Uuid::new_v4();
    claim(&pool, &z.row(), run, "w", 60).await.unwrap().unwrap();
    let (sha, rec) = record("Z", "fail");
    assert!(
        finish(
            &pool,
            run,
            "w",
            "fail",
            "kernel:lean-4.33.1 rejected",
            &sha,
            &rec
        )
        .await
        .unwrap()
    );
    assert!(
        current_set(&pool, &image_sha(), &kernels_sha(), &t.modules_sha256)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!set_holds(&pool, &r).await.unwrap());
    assert!(
        seal(&pool, &t, &image_sha(), &modules)
            .await
            .unwrap()
            .is_none()
    );
}

/// Sealing a replay set reads the publications that wait in its environment again, once: a set
/// sealed before, sealed again, reads nothing (ADR 0045).
#[tokio::test]
async fn sealing_a_set_reads_its_waiting_publications_again_once() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV).await;
    let source = crate::db::batch_publications::tests::waiting_item(&pool, ENV).await;
    let state = || {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (String, i64)>(
                "select bp.state, (select count(*) from publication_source_jobs sj where sj.source_id = $1)
                 from batch_publications bp where bp.source_id = $1",
            )
            .bind(source)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(state().await, ("waiting".into(), 1));
    let modules: Vec<String> = vec!["A".into()];
    let t = template(&modules);
    let a = Planned::new("A", &["A"]);
    let run = Uuid::new_v4();
    claim(&pool, &a.row(), run, "w", 60).await.unwrap().unwrap();
    let (sha, rec) = record("A", "pass");
    assert!(
        finish(&pool, run, "w", "pass", "", &sha, &rec)
            .await
            .unwrap()
    );
    assert!(
        seal(&pool, &t, &image_sha(), &modules)
            .await
            .unwrap()
            .unwrap()
            .first
    );
    assert_eq!(state().await, ("checking_source".into(), 2));
    sqlx::query("update batch_publications set state = 'waiting' where source_id = $1")
        .bind(source)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        !seal(&pool, &t, &image_sha(), &modules)
            .await
            .unwrap()
            .unwrap()
            .first
    );
    assert_eq!(state().await, ("waiting".into(), 2));
}

/// A verify job held for a pending replay waits without using an attempt, says why, and is due at
/// once when the worker lets the holds go. A job claimed or put back since its hold is left alone.
#[tokio::test]
async fn a_held_job_waits_for_its_replay_and_is_let_go() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
        .execute(&pool)
        .await
        .unwrap();
    let candidate: Uuid = sqlx::query_scalar(
        "insert into candidates (source_id, external_id, kind, payload, state)
         values ('s', 'e', 'pair', '{}', 'queued') returning id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let kinds = ["verify".to_string()];
    let classes = ["M".to_string()];
    let job = |candidate: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, Uuid>(
                "insert into jobs (kind, payload) values ('verify', $1) returning id",
            )
            .bind(serde_json::json!({"candidate": candidate.to_string()}))
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let claim = || crate::db::jobs::claim(&pool, "w", &kinds, &classes, 60);
    let state = |id: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (String, i32, bool, Option<String>)>(
                "select state, attempts, run_after <= now(), last_error from jobs where id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };

    let held = job(candidate).await;
    assert_eq!(claim().await.unwrap().unwrap().id, held);
    assert!(
        !hold_job(&pool, held, "other", ENV).await.unwrap(),
        "not its job"
    );
    assert!(hold_job(&pool, held, "w", ENV).await.unwrap());
    let (s, attempts, due, why) = state(held).await;
    assert_eq!((s.as_str(), attempts, due), ("queued", 0, false));
    assert!(
        why.unwrap()
            .contains("replay of the library of environment")
    );
    let reason: Option<String> = sqlx::query_scalar("select reason from candidates where id = $1")
        .bind(candidate)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(reason.unwrap().starts_with("waiting for QED's replay"));
    assert!(claim().await.unwrap().is_none(), "a held job is not due");

    // A job held earlier and claimed since, once its hold ran out, is no longer held.
    let other = job(candidate).await;
    assert_eq!(claim().await.unwrap().unwrap().id, other);
    assert!(hold_job(&pool, other, "w", ENV).await.unwrap());
    sqlx::query("update jobs set run_after = now() + interval '1 hour' where id = $1")
        .bind(other)
        .execute(&pool)
        .await
        .unwrap();

    // While the replay of the environment is pending, its holds stay.
    assert_eq!(release_holds(&pool, Some(ENV)).await.unwrap(), 0);
    assert!(!state(held).await.2);
    // Once it is not, the job is due at once and claimed for its run.
    assert_eq!(release_holds(&pool, None).await.unwrap(), 1);
    let (s, attempts, due, why) = state(held).await;
    assert_eq!((s.as_str(), attempts, due, why), ("queued", 0, true, None));
    let reason: Option<String> = sqlx::query_scalar("select reason from candidates where id = $1")
        .bind(candidate)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        reason, None,
        "the candidate no longer says it waits for the replay"
    );
    assert!(!state(other).await.2, "a job put back since is left alone");
    assert_eq!(claim().await.unwrap().unwrap().id, held);
    let holds: i64 = sqlx::query_scalar("select count(*) from library_replay_holds")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(holds, 0);
}

/// Stops, interruptions, waits and faults in any order never let a root finish more than
/// `MAX_ATTEMPTS` runs, so no root is run to its end again and again until one run passes. From
/// the round-1 security review of stubbi/qed#279.
#[tokio::test]
async fn interruptions_never_add_a_finished_run() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV).await;
    let a = Planned::new("A", &["A"]);
    let expire = "update library_replays set lease_expires_at = now() - interval '1 second'
                  where state = 'running'";
    let mut finished = 0;
    for round in 0..120 {
        run_after_now(&pool).await;
        end_abandoned(&pool, &image_sha(), &kernels_sha())
            .await
            .unwrap();
        let run = Uuid::new_v4();
        let w = format!("w{round}");
        if claim(&pool, &a.row(), run, &w, 60).await.unwrap().is_none() {
            continue;
        }
        match round % 6 {
            0 | 1 | 3 => {
                sqlx::query(expire).execute(&pool).await.unwrap();
            }
            2 => assert!(put_back(&pool, run, &w, "no room", 0).await.unwrap()),
            5 => {
                if !put_back_interrupted(&pool, run, &w, "no room for 16 GiB", 0)
                    .await
                    .unwrap()
                {
                    let (sha, rec) = record("A", "fault");
                    assert!(
                        finish(&pool, run, &w, "fault", "f", &sha, &rec)
                            .await
                            .unwrap()
                    );
                    finished += 1;
                }
            }
            _ => {
                let (sha, rec) = record("A", "fault");
                assert!(
                    finish(&pool, run, &w, "fault", "f", &sha, &rec)
                        .await
                        .unwrap()
                );
                finished += 1;
            }
        }
        assert!(
            finished <= MAX_ATTEMPTS,
            "round {round}: {finished} runs finished"
        );
    }
    let rows = roots(&pool, &image_sha(), &kernels_sha()).await.unwrap();
    assert_eq!(rows[0].outcome.state, "fault");
    assert!(!rows[0].claimable);
}

/// The cluster had no room for a step's retry with more memory: the root goes back without using
/// an attempt and counts an interruption, until it has none left. Then the run ends with its
/// record.
#[tokio::test]
async fn a_retry_without_room_uses_an_interruption() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV).await;
    let a = Planned::new("A", &["A"]);
    let run = Uuid::new_v4();
    assert_eq!(
        super::claim(&pool, &a.row(), run, "w", 60, 0)
            .await
            .unwrap(),
        Some(Claim {
            attempt: 1,
            interruptions: 0,
            run_id: run,
            resumes: 0,
        })
    );
    assert!(
        !put_back_interrupted(&pool, run, "other", "no room", 0)
            .await
            .unwrap(),
        "not its root"
    );
    assert!(
        put_back_interrupted(&pool, run, "w", "no room for 16 GiB", 0)
            .await
            .unwrap()
    );
    let run = Uuid::new_v4();
    assert_eq!(
        super::claim(&pool, &a.row(), run, "w", 60, 0)
            .await
            .unwrap(),
        Some(Claim {
            attempt: 1,
            interruptions: 1,
            run_id: run,
            resumes: 0,
        })
    );
    sqlx::query("update library_replays set interruptions = $1")
        .bind(MAX_INTERRUPTIONS)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        !put_back_interrupted(&pool, run, "w", "no room for 16 GiB", 0)
            .await
            .unwrap(),
        "no interruption left"
    );
    let (sha, rec) = record("A", "fault");
    assert!(
        finish(&pool, run, "w", "fault", "no room", &sha, &rec)
            .await
            .unwrap()
    );
}

/// A new key leaves the old key's rows as they are. One left running by a worker that stopped
/// would keep its run's Jobs and volume from the reaper forever, so the replay under the new key
/// puts it back as interrupted: the stop says nothing about the root, and a return to the old key
/// runs it on the same attempt. A row whose worker is alive, and a row of another image, are left
/// alone.
#[tokio::test]
async fn a_root_left_running_under_other_kernels_is_put_back() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV).await;
    let old = |root: &str| Planned {
        kernels: "c".repeat(64),
        ..Planned::new(root, &[root])
    };
    let (stopped, alive) = (old("A"), old("B"));
    let other_image = Planned {
        image: "d".repeat(64),
        ..old("C")
    };
    let runs = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    for (p, run) in [&stopped, &alive, &other_image].into_iter().zip(runs) {
        claim(&pool, &p.row(), run, "old", 60)
            .await
            .unwrap()
            .unwrap();
    }
    sqlx::query(
        "update library_replays set lease_expires_at = now() - interval '1 second'
         where root in ('A', 'C')",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        end_abandoned(&pool, &image_sha(), &kernels_sha())
            .await
            .unwrap(),
        1
    );
    let mut running: Vec<String> = sqlx::query_scalar(crate::db::runs::RUNNING_SQL)
        .fetch_all(&pool)
        .await
        .unwrap();
    running.sort();
    let mut kept = vec![runs[1].to_string(), runs[2].to_string()];
    kept.sort();
    assert_eq!(running, kept);
    let (state, attempts, interruptions, reason): (String, i32, i32, String) = sqlx::query_as(
        "select state, attempts, interruptions, reason from library_replays where root = 'A'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((state.as_str(), attempts, interruptions), ("waiting", 0, 1));
    assert!(reason.contains("other kernels"), "{reason}");
}

/// A stop seen under other kernels uses no attempt of the root (a revert of a key change, then
/// its revert). From the round-2 security review of stubbi/qed#279.
#[tokio::test]
async fn a_stop_seen_under_other_kernels_uses_no_attempt() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV).await;
    let a = Planned::new("A", &["A"]);
    super::claim(&pool, &a.row(), Uuid::new_v4(), "new", 60, 0)
        .await
        .unwrap()
        .unwrap();
    sqlx::query(
        "update library_replays set lease_expires_at = now() - interval '1 second'
         where state = 'running'",
    )
    .execute(&pool)
    .await
    .unwrap();
    // The reverted worker replays the image under other kernels.
    assert_eq!(
        end_abandoned(&pool, &image_sha(), &"c".repeat(64))
            .await
            .unwrap(),
        1
    );
    run_after_now(&pool).await;
    let again_run = Uuid::new_v4();
    let again = super::claim(&pool, &a.row(), again_run, "new-again", 60, 0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        again,
        Claim {
            attempt: 1,
            interruptions: 1,
            run_id: again_run,
            resumes: 0,
        }
    );
}

/// Interruptions counted under other kernels count against the cap like any other. A root put
/// back that way with none left still ends in a recorded fault once its own key's worker stops on
/// its last attempt.
#[tokio::test]
async fn interruptions_seen_under_other_kernels_still_end_in_a_recorded_fault() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV).await;
    let a = Planned::new("A", &["A"]);
    super::claim(&pool, &a.row(), Uuid::new_v4(), "w", 60, 0)
        .await
        .unwrap()
        .unwrap();
    let expire = "update library_replays set lease_expires_at = now() - interval '1 second'
                  where state = 'running'";
    sqlx::query("update library_replays set attempts = $1, interruptions = $2")
        .bind(MAX_ATTEMPTS)
        .bind(MAX_INTERRUPTIONS)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(expire).execute(&pool).await.unwrap();
    assert_eq!(
        end_abandoned(&pool, &image_sha(), &"c".repeat(64))
            .await
            .unwrap(),
        1
    );
    run_after_now(&pool).await;
    assert_eq!(
        claim(&pool, &a.row(), Uuid::new_v4(), "w2", 60)
            .await
            .unwrap(),
        Some(MAX_ATTEMPTS),
        "the same attempt runs again"
    );
    sqlx::query(expire).execute(&pool).await.unwrap();
    assert_eq!(
        claim(&pool, &a.row(), Uuid::new_v4(), "w3", 60)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        end_abandoned(&pool, &image_sha(), &kernels_sha())
            .await
            .unwrap(),
        1
    );
    let (state, record): (String, Option<Value>) =
        sqlx::query_as("select state, record from library_replays")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(state, "fault");
    assert_eq!(record.unwrap()["schema"], ABANDONED_SCHEMA);
}

/// `end_abandoned` under one key touches only expired `running` rows of its image. Settled and
/// waiting rows of other keys keep their state, attempts and record. From the round-2 security
/// review of stubbi/qed#279.
#[tokio::test]
async fn end_abandoned_leaves_settled_and_waiting_rows_of_other_keys() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV).await;
    let old = |root: &str| Planned {
        kernels: "c".repeat(64),
        ..Planned::new(root, &[root])
    };
    let rows = [old("P"), old("F"), old("Q"), old("W"), old("L")];
    let mut runs = Vec::new();
    for p in &rows {
        let run = Uuid::new_v4();
        claim(&pool, &p.row(), run, "old", 600)
            .await
            .unwrap()
            .unwrap();
        runs.push(run);
    }
    for (i, state) in [(0, "pass"), (1, "fail"), (2, "fault")] {
        let (sha, rec) = record(&rows[i].root, state);
        assert!(
            finish(&pool, runs[i], "old", state, "r", &sha, &rec)
                .await
                .unwrap()
        );
    }
    assert!(put_back(&pool, runs[3], "old", "no room", 0).await.unwrap());
    let snapshot = || async {
        sqlx::query_as::<_, (String, String, i32, i32, Option<String>)>(
            "select root, state, attempts, interruptions, record_sha256 from library_replays
             order by root",
        )
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    let before = snapshot().await;
    assert_eq!(
        end_abandoned(&pool, &image_sha(), &kernels_sha())
            .await
            .unwrap(),
        0
    );
    assert_eq!(snapshot().await, before);
}

/// Within `adopt_secs` of a stop the next claim keeps the stopped run, whose Jobs and volume the
/// reaper keeps until then, and counts it taken up; a lease that ran out within it does the same.
/// Without a window the root runs under a run of its own (ADR 0053).
#[tokio::test]
async fn a_root_put_back_by_a_stop_keeps_its_run_within_the_window() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV).await;
    let a = Planned::new("A", &["A"]);
    let running = || async {
        sqlx::query_scalar::<_, String>(crate::db::runs::RUNNING_SQL)
            .fetch_all(&pool)
            .await
            .unwrap()
    };
    let run = Uuid::new_v4();
    super::claim(&pool, &a.row(), run, "w", 60, 1800)
        .await
        .unwrap()
        .unwrap();
    assert!(
        put_back_stopped(&pool, run, "w", "the worker stopped", 1800)
            .await
            .unwrap()
    );
    assert!(running().await.contains(&run.to_string()), "its Jobs stay");
    let again = super::claim(&pool, &a.row(), Uuid::new_v4(), "w2", 60, 1800)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (again.run_id, again.resumes, again.interruptions),
        (run, 1, 1)
    );
    sqlx::query("update library_replays set lease_expires_at = now() - interval '1 second'")
        .execute(&pool)
        .await
        .unwrap();
    let third = super::claim(&pool, &a.row(), Uuid::new_v4(), "w3", 60, 1800)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (third.run_id, third.resumes),
        (run, 2),
        "a lease that ran out"
    );
    assert!(
        put_back_stopped(&pool, run, "w3", "the worker stopped", 0)
            .await
            .unwrap()
    );
    assert!(!running().await.contains(&run.to_string()), "the reaper's");
    let fresh = Uuid::new_v4();
    let fourth = super::claim(&pool, &a.row(), fresh, "w4", 60, 1800)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((fourth.run_id, fourth.resumes), (fresh, 0));
}

/// A root whose lease ran out, taken over on an attempt of its own once its interruptions are
/// used, runs under a run of its own: another attempt is not the same run (ADR 0025, decision 4).
#[tokio::test]
async fn a_takeover_that_uses_an_attempt_runs_under_a_run_of_its_own() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV).await;
    let a = Planned::new("A", &["A"]);
    let run = Uuid::new_v4();
    super::claim(&pool, &a.row(), run, "w", 60, 1800)
        .await
        .unwrap()
        .unwrap();
    sqlx::query(
        "update library_replays set lease_expires_at = now() - interval '1 second',
                interruptions = $1",
    )
    .bind(super::MAX_INTERRUPTIONS)
    .execute(&pool)
    .await
    .unwrap();
    let fresh = Uuid::new_v4();
    let again = super::claim(&pool, &a.row(), fresh, "w2", 60, 1800)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((again.run_id, again.resumes), (fresh, 0));
}

/// A worker told to stop puts its root back (`run_root`'s `cancel`). That run was cut off without
/// a record, so it counts as an interruption, and it uses no attempt. From the round-2 security
/// review of stubbi/qed#279.
#[tokio::test]
async fn a_stopped_worker_that_puts_its_root_back_counts_an_interruption() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV).await;
    let a = Planned::new("A", &["A"]);
    let run = Uuid::new_v4();
    super::claim(&pool, &a.row(), run, "w", 60, 0)
        .await
        .unwrap()
        .unwrap();
    assert!(
        put_back_stopped(&pool, run, "w", "the worker stopped", 0)
            .await
            .unwrap()
    );
    let again_run = Uuid::new_v4();
    let again = super::claim(&pool, &a.row(), again_run, "w2", 60, 0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        again,
        Claim {
            attempt: 1,
            interruptions: 1,
            run_id: again_run,
            resumes: 0,
        },
        "the first run was cut off when its worker stopped"
    );
    // With no interruption left, a stopping worker still puts the root back: the run cannot be
    // recorded, and the stop is not the root's.
    sqlx::query("update library_replays set interruptions = $1")
        .bind(MAX_INTERRUPTIONS)
        .execute(&pool)
        .await
        .unwrap();
    let run = Uuid::new_v4();
    sqlx::query("update library_replays set run_id = $1")
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        put_back_stopped(&pool, run, "w2", "the worker stopped", 0)
            .await
            .unwrap()
    );
    let (state, attempts, interruptions): (String, i32, i32) =
        sqlx::query_as("select state, attempts, interruptions from library_replays")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        (state.as_str(), attempts, interruptions),
        ("waiting", 0, MAX_INTERRUPTIONS + 1)
    );
}

/// How long the root's wait for room lasts from now, in seconds, rounded.
async fn room_wait(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "select round(extract(epoch from run_after - now()))::bigint from library_replays",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Each wait for room since a root's last record doubles the one before, up to fifteen minutes,
/// whether or not it uses an interruption; the record starts the waits again from the shortest.
#[tokio::test]
async fn waits_for_room_double_up_to_a_bound_and_a_record_resets_them() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV).await;
    let a = Planned::new("A", &["A"]);
    let mut waits = Vec::new();
    for i in 0..8 {
        run_after_now(&pool).await;
        let run = Uuid::new_v4();
        assert_eq!(claim(&pool, &a.row(), run, "w", 60).await.unwrap(), Some(1));
        if i % 2 == 0 {
            assert!(put_back(&pool, run, "w", "no room", 60).await.unwrap());
        } else {
            assert!(
                put_back_interrupted(&pool, run, "w", "no room", 60)
                    .await
                    .unwrap()
            );
        }
        waits.push(room_wait(&pool).await);
    }
    let bound = MAX_ROOM_WAIT_SECS;
    assert_eq!(waits, [60, 120, 240, 480, bound, bound, bound, bound]);
    let room_waits: i32 = sqlx::query_scalar("select room_waits from library_replays")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(room_waits, 8);
    // A fault's record starts them again.
    run_after_now(&pool).await;
    let run = Uuid::new_v4();
    assert_eq!(claim(&pool, &a.row(), run, "w", 60).await.unwrap(), Some(1));
    let (sha, rec) = record("A", "fault");
    assert!(
        finish(&pool, run, "w", "fault", "f", &sha, &rec)
            .await
            .unwrap()
    );
    let rows = roots(&pool, &image_sha(), &kernels_sha()).await.unwrap();
    assert_eq!(rows[0].room_waits, 0);
    assert_eq!(rows[0].fault_record.as_ref(), Some(&rec));
    run_after_now(&pool).await;
    let run = Uuid::new_v4();
    assert_eq!(claim(&pool, &a.row(), run, "w", 60).await.unwrap(), Some(2));
    assert!(put_back(&pool, run, "w", "no room", 60).await.unwrap());
    assert_eq!(room_wait(&pool).await, 60);
    // A wait of 0 stays 0, as a stopping worker's put-back asks.
    run_after_now(&pool).await;
    let run = Uuid::new_v4();
    assert_eq!(claim(&pool, &a.row(), run, "w", 60).await.unwrap(), Some(2));
    assert!(put_back(&pool, run, "w", "no room", 0).await.unwrap());
    assert_eq!(room_wait(&pool).await, 0);
}

/// A split names a faulted root and is written once; it needs the root's fault row, and the worker
/// may not change or remove it. Each root keeps when its row was first written.
#[tokio::test]
async fn a_split_is_recorded_once_for_a_faulted_root() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV).await;
    let a = Planned::new("A..B", &["A", "B"]);
    let (image, kernels) = (image_sha(), kernels_sha());
    let split_a = || {
        split(
            &pool,
            &image,
            &kernels,
            "A..B",
            &a.modules_sha256,
            "out of memory",
        )
    };
    assert!(!split_a().await.unwrap(), "no row yet");
    let run = Uuid::new_v4();
    assert_eq!(claim(&pool, &a.row(), run, "w", 60).await.unwrap(), Some(1));
    assert!(!split_a().await.unwrap(), "running, not a fault");
    let (sha, rec) = record("A..B", "fault");
    assert!(
        finish(&pool, run, "w", "fault", "f", &sha, &rec)
            .await
            .unwrap()
    );
    assert!(split_a().await.unwrap());
    assert!(!split_a().await.unwrap(), "once");
    let got = splits(&pool, &image, &kernels).await.unwrap();
    assert_eq!(
        got.into_iter().collect::<Vec<_>>(),
        [("A..B".to_string(), a.modules_sha256.clone())]
    );
    assert!(
        splits(&pool, &image, &"c".repeat(64))
            .await
            .unwrap()
            .is_empty()
    );
    let rows = roots(&pool, &image, &kernels).await.unwrap();
    assert!(rows[0].created_at <= chrono::Utc::now());
    assert!(rows[0].finished_at.is_some());
    assert!(!rows[0].live);
}

/// The worker's plan for an image is one row per key, replaced on each write.
#[tokio::test]
async fn the_plan_of_a_replay_is_one_row_per_key() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    environment(&pool, ENV).await;
    let (image, kernels) = (image_sha(), kernels_sha());
    let mut plan = Plan {
        image_sha256: &image,
        kernels_sha256: &kernels,
        environment_id: ENV,
        mode: "shared",
        modules_per_root: 64,
        runs: 1,
        memory_bytes: vec![10 << 30, 16 << 30, 20 << 30],
        modules: 4000,
        roots: 70,
        split: 0,
        left_roots: 70,
        stuck: serde_json::json!([]),
        state: "pending",
        started_at: None,
        progress_at: None,
    };
    write_plan(&pool, &plan).await.unwrap();
    plan.state = "stuck";
    plan.split = 2;
    plan.roots = 72;
    plan.stuck = serde_json::json!([{"root": "X", "modules_sha256": "d", "why": "w"}]);
    plan.started_at = Some(chrono::Utc::now());
    write_plan(&pool, &plan).await.unwrap();
    let rows: Vec<(String, i32, i32, Vec<i64>, Value)> =
        sqlx::query_as("select state, roots, split, memory_bytes, stuck from library_replay_plans")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        rows,
        [(
            "stuck".to_string(),
            72,
            2,
            vec![10 << 30, 16 << 30, 20 << 30],
            plan.stuck.clone()
        )]
    );
    plan.state = "lost";
    assert!(
        write_plan(&pool, &plan).await.is_err(),
        "a state the status does not know"
    );
}
