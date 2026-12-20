//! The replay rows and sets that QED keeps as history, against Postgres. Needs `DATABASE_URL`.

use uuid::Uuid;

use super::*;
use crate::db::testdb;

const ENV: &str = "v4.33.1-fc-test";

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

/// Store `set` as the replay of ADR 0048 sealed it, so that a run that names it lists on it while
/// no root of its replay failed.
pub(crate) async fn store_set(pool: &PgPool, set: &LibraryReplaySet) {
    let image = crate::library_replay::image_sha256(&set.image).unwrap();
    sqlx::query(
        "insert into library_replay_sets
            (sha256, image_sha256, kernels_sha256, modules_sha256, environment_id, set)
         values ($1, $2, $3, $4, $5, $6)",
    )
    .bind(set.sha256().unwrap())
    .bind(image)
    .bind(&set.kernels_sha256)
    .bind(&set.modules_sha256)
    .bind(&set.environment)
    .bind(serde_json::to_value(set).unwrap())
    .execute(pool)
    .await
    .unwrap();
}

/// Hold verify job `job`, which `worker` claimed, for the replay of `environment`, as a worker of
/// a release before ADR 0058 did (ADR 0048, decision 7): the job is due in six hours, and it and
/// its candidate say why.
pub(crate) async fn hold(pool: &PgPool, job: Uuid, worker: &str, environment: &str) -> bool {
    let why = format!("{HOLD_WHY}{environment}{HOLD_WHY_END}");
    let held: i64 = sqlx::query_scalar(
        "with held as (
            update jobs set state = 'queued', attempts = greatest(attempts - 1, 0),
                   run_after = now() + interval '6 hours', last_error = $4,
                   locked_by = null, lease_expires_at = null, updated_at = now()
            where id = $1 and locked_by = $2 and state = 'running'
            returning id, payload, run_after
         ), noted as (
            insert into library_replay_holds (job_id, environment_id, until)
            select id, $3, run_after from held
            returning job_id
         ), candidate as (
            update candidates c set reason = $4, updated_at = now()
            from held h
            where c.id = (h.payload->>'candidate')::uuid and c.state = 'queued'
            returning c.id
         )
         select count(*) from held",
    )
    .bind(job)
    .bind(worker)
    .bind(environment)
    .bind(&why)
    .fetch_one(pool)
    .await
    .unwrap();
    held == 1
}

/// A set the database holds counts while no root of its replay failed; one it does not hold, one
/// of other kernels, or one whose replay has a failed root, does not.
#[tokio::test]
async fn a_set_holds_only_while_the_database_holds_it_and_nothing_failed() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let set = crate::library_replay::tests::set();
    environment(&pool, &set.environment).await;
    let r = set.reference().unwrap();
    assert!(!set_holds(&pool, &r).await.unwrap(), "not stored");
    store_set(&pool, &set).await;
    assert!(set_holds(&pool, &r).await.unwrap());
    let mut other = r.clone();
    other.kernels_sha256 = "8".repeat(64);
    assert!(!set_holds(&pool, &other).await.unwrap(), "other kernels");
    sqlx::query(
        "insert into library_replays
            (image_sha256, kernels_sha256, root, modules_sha256, environment_id, kernel_profile,
             modules, mode, state, attempts, run_id, record_sha256, record, finished_at)
         values ($1, $2, 'Z', $3, $4, $5, array['Z'], 'per-module', 'fail', 1,
                 gen_random_uuid(), repeat('c', 64), '{}', now())",
    )
    .bind(crate::library_replay::image_sha256(&set.image).unwrap())
    .bind(&set.kernels_sha256)
    .bind(crate::library_replay::modules_sha256(&["Z".into()]))
    .bind(&set.environment)
    .bind(&set.kernel_profile)
    .execute(&pool)
    .await
    .unwrap();
    assert!(!set_holds(&pool, &r).await.unwrap(), "a root failed");
}

/// A verify job held for a replay by a worker of an earlier release is due at once when a worker
/// starts, and its candidate no longer says it waits; a job put back since its hold is left
/// alone. Letting the jobs go again changes nothing more.
#[tokio::test]
async fn held_jobs_are_let_go_once() {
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
    let job = || {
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
    let reason = || {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, Option<String>>("select reason from candidates where id = $1")
                .bind(candidate)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };

    let held = job().await;
    assert_eq!(claim().await.unwrap().unwrap().id, held);
    assert!(hold(&pool, held, "w", ENV).await);
    let (s, attempts, due, _) = state(held).await;
    assert_eq!((s.as_str(), attempts, due), ("queued", 0, false));
    assert!(
        reason()
            .await
            .unwrap()
            .starts_with("waiting for QED's replay")
    );
    assert!(claim().await.unwrap().is_none(), "a held job is not due");

    // A job held and put back since with another due time is no longer held.
    let other = job().await;
    assert_eq!(claim().await.unwrap().unwrap().id, other);
    assert!(hold(&pool, other, "w", ENV).await);
    sqlx::query("update jobs set run_after = now() + interval '1 hour' where id = $1")
        .bind(other)
        .execute(&pool)
        .await
        .unwrap();

    assert_eq!(release_holds(&pool).await.unwrap(), 1);
    let (s, attempts, due, why) = state(held).await;
    assert_eq!((s.as_str(), attempts, due, why), ("queued", 0, true, None));
    assert_eq!(
        reason().await,
        None,
        "the candidate no longer says it waits for the replay"
    );
    assert!(!state(other).await.2, "a job put back since is left alone");
    let holds: i64 = sqlx::query_scalar("select count(*) from library_replay_holds")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(holds, 0);
    assert_eq!(release_holds(&pool).await.unwrap(), 0, "idempotent");
    assert_eq!(claim().await.unwrap().unwrap().id, held);
}
