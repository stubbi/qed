//! What `store` and `store_and_enqueue` write, and how sweeps take up what they stored: each
//! candidate in its repository's (or directory's) own project with the repository's licence,
//! nothing twice, the source's cursor only after the runs are queued, and a fault tried again once
//! per sweep. Needs `DATABASE_URL`; skipped without it.

use qed_worker::declared::{self, Repositories};
use qed_worker::ingest::{self, Discovery, SourceAdapter};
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

/// One declared project in a directory of its repository, at a commit of `digit`s, as
/// `declared::enqueue` stores it, with `cursor` as the source's next cursor.
async fn declared_project(digit: char, cursor: Value) -> (Repositories, Discovery) {
    let line = format!(
        "https://github.com/owner/proofs {} v4.33.1-mathlib-0df444a3 L path=projects/eth licence=MIT",
        digit.to_string().repeat(40)
    );
    let adapter = Repositories::new(&declared::parse(&line).unwrap()).unwrap();
    let mut d = adapter.discover(&json!({}), None).await.unwrap();
    d.cursor = cursor;
    (adapter, d)
}

#[tokio::test]
async fn a_candidate_is_stored_once_in_its_own_project_and_the_cursor_follows_the_runs() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL is not set: skipping");
        return;
    };
    let (adapter, d) = declared_project('a', json!({"declared": 1})).await;
    let todo = ingest::store(&pool, &adapter, &d).await.unwrap();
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
    assert_eq!(ingest::store(&pool, &adapter, &d).await.unwrap(), todo);

    // The cursor moves only once the runs are queued, and a stale cursor is refused.
    let initial = json!({});
    sqlx::query("alter table jobs add constraint hold_ingest check (kind <> 'verify')")
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        ingest::store_and_enqueue(&pool, &adapter, &initial, &d)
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
        ingest::store_and_enqueue(&pool, &adapter, &initial, &d)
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
        ingest::store_and_enqueue(&pool, &adapter, &initial, &d)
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
    let (adapter, d) = declared_project('b', json!({})).await;
    let todo = ingest::store(&pool, &adapter, &d).await.unwrap();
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

/// A fault retry is batch work, unless an open learner check waits for the draft or for the
/// task's reference: then it is interactive, as the check was, and does not wait behind the
/// registry's backlog. A settled check waits for nothing.
#[tokio::test]
async fn a_fault_retry_is_interactive_while_a_learner_waits() {
    let Some(pool) = pool().await else {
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
        let id: uuid::Uuid = sqlx::query_scalar(
            "insert into candidates (source_id, external_id, kind, visibility, state, cost_class)
             values ('native', $1, 'build', 'private', 'fault', 'S') returning id",
        )
        .bind(format!("d{n}"))
        .fetch_one(&pool)
        .await
        .unwrap();
        drafts.push(id);
    }
    let learner: uuid::Uuid = sqlx::query_scalar(
        "insert into learners (guest_sha256) values (repeat('a', 64)) returning id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    // Open: draft 0 and its reference 1. Settled: draft 2. Draft 3 has no check.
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
    assert_eq!(
        qed_worker::sweep::retry_faults(&pool, "sweep-learn", 200)
            .await
            .unwrap(),
        4
    );
    let interactive = qed_core::db::jobs::INTERACTIVE_PRIORITY;
    for (draft, want) in drafts.iter().zip([interactive, interactive, 150, 150]) {
        let (priority, state): (i32, String) = sqlx::query_as(
            "select j.priority, c.state from jobs j join candidates c on c.id = $1
             where j.kind = 'verify' and j.payload->>'candidate' = $1::text",
        )
        .bind(draft)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((priority, state.as_str()), (want, "queued"), "{draft}");
    }
}
