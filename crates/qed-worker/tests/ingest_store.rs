//! What the two network adapters store: candidates under neutral sources, each in its repository's
//! (or directory's) own project with the repository's licence and credit, queued only when an
//! environment can check it, and nothing twice. Reads recorded responses (tests/data); needs
//! `DATABASE_URL` and is skipped without it.

use std::sync::Arc;

use qed_worker::ingest::{
    self, SourceAdapter, environments::EnvSummary, fetch::Fetch, fetch::RecordedFetch, palomar,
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
}
