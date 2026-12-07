//! What the two network adapters store: candidates under neutral sources, each in its repository's
//! (or directory's) own project with the repository's licence and credit, queued only when an
//! environment can check it, and nothing twice. Reads recorded responses (tests/data); needs
//! `DATABASE_URL` and is skipped without it.

use std::sync::Arc;

use qed_worker::ingest::{
    self, Discovery, SourceAdapter, environments::EnvSummary, erdos, fetch::Fetch,
    fetch::RecordedFetch, palomar,
};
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

fn data(p: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(p)
}

fn envs() -> Vec<EnvSummary> {
    EnvSummary::load(&data("environments-day-one.json")).unwrap()
}

#[tokio::test]
async fn registry_entries_are_stored_under_a_neutral_source() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL is not set: skipping");
        return;
    };
    let fetch = Arc::new(RecordedFetch::open(&data("palomar")).unwrap());
    let adapter = palomar::Registry {
        source: palomar::source(),
        fetch: fetch.clone(),
        base: palomar::BASE.into(),
        environments: envs(),
        full: false,
    };
    let mut d = adapter.discover(&json!({}), Some(25)).await.unwrap();
    // A day-one entry in a directory, which an environment can check.
    let body = fetch
        .get(
            &format!(
                "{}/entries/PALOMAR-2026-09-20-000008-v1.json",
                palomar::BASE
            ),
            1 << 20,
        )
        .await
        .unwrap()
        .unwrap();
    let record: Value = serde_json::from_slice(&body).unwrap();
    d.candidates
        .push(palomar::candidate_of(&record, &envs(), "formalizations").unwrap());
    let todo = ingest::store(&pool, &adapter, &d).await.unwrap();
    assert_eq!(
        todo.len(),
        1,
        "only the entry an environment can check needs a run"
    );

    let (name, url): (String, Option<String>) =
        sqlx::query_as("select name, url from sources where id = 'formalizations'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        !name.to_lowercase().contains("palomar") && url.is_none(),
        "{name}"
    );
    let states: Vec<(String, i64)> = sqlx::query_as(
        "select state, count(*) from candidates where source_id = 'formalizations' group by state order by state",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        states,
        vec![("new".to_string(), 1), ("skipped".to_string(), 23)]
    );
    let (class, credit, env, key, licence): (
        String,
        Value,
        Option<String>,
        String,
        Option<String>,
    ) = sqlx::query_as(
        "select c.cost_class, c.payload->'credit', c.payload->>'environment', p.repo_key, p.licence
             from candidates c join projects p on p.id = c.project_id where c.id = $1",
    )
    .bind(todo[0])
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(class, "L");
    assert!(
        credit["authors"].as_array().is_some_and(|a| !a.is_empty()),
        "{credit}"
    );
    assert_eq!(env.as_deref(), Some("v4.33.1-mathlib-0df444a3"));
    assert_eq!(key, "github.com/linrock/math-proofs//erdos-973");
    assert_eq!(licence.as_deref(), Some("MIT"));
    // The registry's own word is internal provenance only.
    let said: Value =
        sqlx::query_scalar("select claim->'index_says' from provenance where candidate_id = $1")
            .bind(todo[0])
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(said.get("trust").is_some(), "{said}");

    // The same discovery again changes nothing: the one candidate still waits for its run (the
    // job's idempotency key keeps it to one run), and the skipped ones stay skipped.
    assert_eq!(ingest::store(&pool, &adapter, &d).await.unwrap(), todo);
    let initial = json!({});
    sqlx::query("alter table jobs add constraint hold_ingest check (kind <> 'verify')")
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        ingest::store_and_enqueue(&pool, &adapter, &initial, &d, false)
            .await
            .is_err()
    );
    assert_eq!(
        qed_core::db::registry::cursor(&pool, "formalizations")
            .await
            .unwrap(),
        initial
    );
    sqlx::query("alter table jobs drop constraint hold_ingest")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        ingest::store_and_enqueue(&pool, &adapter, &initial, &d, false)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        qed_core::db::registry::cursor(&pool, "formalizations")
            .await
            .unwrap(),
        d.cursor
    );
    assert!(
        ingest::store_and_enqueue(&pool, &adapter, &initial, &d, false)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn linked_solutions_are_stored_only_with_a_licence() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL is not set: skipping");
        return;
    };
    let adapter = erdos::ErdosProblems {
        full: false,
        source: erdos::source(),
        fetch: Arc::new(RecordedFetch::open(&data("erdos")).unwrap()),
        commit: erdos::DATABASE_COMMIT.into(),
        environments: envs(),
    };
    let d: Discovery = adapter.discover(&json!({}), None).await.unwrap();
    let todo = ingest::store(&pool, &adapter, &d).await.unwrap();
    assert_eq!(todo.len(), 5);
    let n: i64 =
        sqlx::query_scalar("select count(*) from candidates where source_id = 'linked-solutions'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        n, 47,
        "refused links, such as those of unlicensed repositories, are not stored"
    );
    let unlicensed: i64 =
        sqlx::query_scalar("select count(*) from projects where repo_key like 'github.com/plby/%'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        unlicensed, 0,
        "an unlicensed repository gets no project page"
    );
    let nameless: i64 = sqlx::query_scalar(
        "select count(*) from projects p join candidates c on c.project_id = p.id
         where c.source_id = 'linked-solutions' and p.licence is null",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        nameless, 0,
        "every stored project carries its repository's licence"
    );
}

#[tokio::test]
async fn a_fault_is_tried_again_once_per_sweep() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL is not set: skipping");
        return;
    };
    let fetch = Arc::new(RecordedFetch::open(&data("palomar")).unwrap());
    let adapter = palomar::Registry {
        source: palomar::source(),
        fetch: fetch.clone(),
        base: palomar::BASE.into(),
        environments: envs(),
        full: false,
    };
    let mut d = adapter.discover(&json!({}), Some(25)).await.unwrap();
    let body = fetch
        .get(
            &format!(
                "{}/entries/PALOMAR-2026-09-20-000008-v1.json",
                palomar::BASE
            ),
            1 << 20,
        )
        .await
        .unwrap()
        .unwrap();
    let record: Value = serde_json::from_slice(&body).unwrap();
    d.candidates
        .push(palomar::candidate_of(&record, &envs(), "formalizations").unwrap());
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
