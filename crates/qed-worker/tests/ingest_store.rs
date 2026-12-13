//! What `store` and `store_and_enqueue` write, and how sweeps take up what they stored: each
//! candidate in its repository's (or directory's) own project with the repository's licence,
//! nothing twice, the source's cursor only after the runs are queued, and a fault tried again once
//! per sweep. Needs `DATABASE_URL`; skipped without it.

use async_trait::async_trait;
use qed_worker::ingest::{self, Discovery, SourceAdapter, SourceInfo};
use serde_json::{Value, json};
use sqlx::PgPool;

async fn pool() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL").ok()?;
    let admin = qed_core::db::connect(&url, 2, 60_000)
        .await
        .expect("DATABASE_URL is set, so the database must answer");
    qed_core::db::create_trgm(&admin).await.unwrap();
    let schema = format!("t_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("create schema {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let sep = if url.contains('?') { '&' } else { '?' };
    let pool = qed_core::db::connect(
        &format!("{url}{sep}options=-csearch_path%3D{schema},public"),
        4,
        60_000,
    )
    .await
    .unwrap();
    qed_core::db::migrate(&pool).await.unwrap();
    Some(pool)
}

/// The source of declared projects, as `declared::enqueue` stores them.
struct Repositories;

#[async_trait]
impl SourceAdapter for Repositories {
    fn info(&self) -> SourceInfo {
        SourceInfo {
            id: "repositories".into(),
            name: "Repositories".into(),
            kind: "repository".into(),
            url: None,
            licence: None,
        }
    }
    async fn discover(&self, _: &Value, _: Option<usize>) -> anyhow::Result<Discovery> {
        unreachable!("the tests store discoveries they build")
    }
}

/// One declared project in a directory of its repository, at a commit of `digit`s.
fn discovery(digit: char, cursor: Value) -> Discovery {
    let mut f = ingest::git_repo::project_candidate_at(
        "repositories",
        "https://github.com/owner/proofs",
        &digit.to_string().repeat(40),
        Some("projects/eth"),
        &["comparator.json".to_string()],
        json!({"declared": true}),
    )
    .unwrap();
    f.environment = Some("v4.33.1-mathlib-0df444a3".into());
    f.licence = Some("MIT".into());
    f.cost_class = Some("L");
    Discovery {
        project: None,
        candidates: vec![f],
        cursor,
    }
}

#[tokio::test]
async fn a_candidate_is_stored_once_in_its_own_project_and_the_cursor_follows_the_runs() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL is not set: skipping");
        return;
    };
    let d = discovery('a', json!({"declared": 1}));
    let todo = ingest::store(&pool, &Repositories, &d).await.unwrap();
    assert_eq!(todo.len(), 1);
    let (class, env, key, licence): (String, Option<String>, String, Option<String>) =
        sqlx::query_as(
            "select c.cost_class, c.payload->>'environment', p.repo_key, p.licence
             from candidates c join projects p on p.id = c.project_id where c.id = $1",
        )
        .bind(todo[0])
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(class, "L");
    assert_eq!(env.as_deref(), Some("v4.33.1-mathlib-0df444a3"));
    assert_eq!(key, "github.com/owner/proofs//projects/eth");
    assert_eq!(licence.as_deref(), Some("MIT"));

    // The same discovery again changes nothing: the candidate still waits for its run (the job's
    // idempotency key keeps it to one run).
    assert_eq!(ingest::store(&pool, &Repositories, &d).await.unwrap(), todo);

    // The cursor moves only once the runs are queued, and a stale cursor is refused.
    let initial = json!({});
    sqlx::query("alter table jobs add constraint hold_ingest check (kind <> 'verify')")
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        ingest::store_and_enqueue(&pool, &Repositories, &initial, &d)
            .await
            .is_err()
    );
    assert_eq!(
        qed_core::db::registry::cursor(&pool, "repositories")
            .await
            .unwrap(),
        initial
    );
    sqlx::query("alter table jobs drop constraint hold_ingest")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        ingest::store_and_enqueue(&pool, &Repositories, &initial, &d)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        qed_core::db::registry::cursor(&pool, "repositories")
            .await
            .unwrap(),
        d.cursor
    );
    assert!(
        ingest::store_and_enqueue(&pool, &Repositories, &initial, &d)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_fault_is_tried_again_once_per_sweep() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL is not set: skipping");
        return;
    };
    let d = discovery('b', json!({}));
    let todo = ingest::store(&pool, &Repositories, &d).await.unwrap();
    let c = todo[0];
    let fault = || async {
        sqlx::query("update candidates set state = 'fault' where id = $1")
            .bind(c)
            .execute(&pool)
            .await
            .unwrap();
    };
    let verify_jobs = || async {
        sqlx::query_scalar::<_, i64>(
            "select count(*) from jobs where kind = 'verify' and payload->>'candidate' = $1",
        )
        .bind(c.to_string())
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let retry = |tag: &'static str| {
        let pool = pool.clone();
        async move {
            qed_worker::sweep::retry_faults(&pool, tag, 200)
                .await
                .unwrap()
        }
    };

    // The job that faulted waits out its backoff: no second job beside it.
    fault().await;
    sqlx::query(
        "insert into jobs (kind, payload, idempotency_key, run_after, attempts)
         values ('verify', $1, 'verify:backoff', now() + interval '30 seconds', 1)",
    )
    .bind(json!({"candidate": c.to_string()}))
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(retry("sweep-0").await, 0);
    assert_eq!(verify_jobs().await, 1);
    sqlx::query("update jobs set state = 'done' where idempotency_key = 'verify:backoff'")
        .execute(&pool)
        .await
        .unwrap();

    // A learner's resubmission holds the candidate's lock and queues it again; the sweep waits for
    // that, then finds nothing to do.
    let mut learner = pool.begin().await.unwrap();
    sqlx::query("select 1 from candidates where id = $1 for update")
        .bind(c)
        .execute(&mut *learner)
        .await
        .unwrap();
    sqlx::query("update candidates set state = 'queued' where id = $1")
        .bind(c)
        .execute(&mut *learner)
        .await
        .unwrap();
    let sweep = tokio::spawn(retry("sweep-1"));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    learner.commit().await.unwrap();
    assert_eq!(sweep.await.unwrap(), 0);
    assert_eq!(verify_jobs().await, 1);

    fault().await;
    assert_eq!(retry("sweep-a").await, 1);
    let (state,): (String,) = sqlx::query_as("select state from candidates where id = $1")
        .bind(c)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(state, "queued");
    let (attempts,): (i32,) = sqlx::query_as(
        "select max_attempts from jobs where kind = 'verify' and payload->>'candidate' = $1
           and idempotency_key like 'verify:%:sweep-a:%'",
    )
    .bind(c.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(attempts, 1, "one attempt per sweep");
    // The same sweep again queues nothing; a candidate that is not in fault is left alone.
    assert_eq!(
        qed_worker::sweep::retry_faults(&pool, "sweep-a", 200)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        qed_worker::sweep::retry_faults(&pool, "sweep-b", 200)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn background_sweeps_do_not_run_private_verification_requests_again() {
    let Some(pool) = pool().await else {
        return;
    };
    sqlx::query("insert into sources(id,name,kind) values('verification-requests','Private requests','submissions')").execute(&pool).await.unwrap();
    let id:uuid::Uuid=sqlx::query_scalar("insert into candidates(source_id,external_id,kind,state,visibility) values('verification-requests','fixture','pair','fault','private') returning id").fetch_one(&pool).await.unwrap();
    assert_eq!(
        qed_worker::sweep::retry_faults(&pool, "batch-test", 100)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        qed_worker::sweep::enqueue_verify(&pool, &[id], "batch-test", 100, None)
            .await
            .unwrap(),
        0
    );
}
