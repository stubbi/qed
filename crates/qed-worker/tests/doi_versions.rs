//! A project version gets a DOI only from a passing run whose counted kernels met the listing rule
//! when the worker recorded it: never from one that took its library as given with no basis
//! (ADR 0021, ADR 0058), and never from a run recorded before the worker stored that (docs/dois.md).
//! Needs `DATABASE_URL`; skipped without it.

use std::sync::Arc;

use chrono::Utc;
use qed_doi::{DoiService, MemoryRegistrar, PgDoiStore, ServiceConfig};
use sqlx::PgPool;
use uuid::Uuid;

async fn pool() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL").ok()?;
    let admin = qed_core::db::connect(&url, 2, 60_000)
        .await
        .expect("DATABASE_URL is set, so the database must answer");
    qed_core::db::create_trgm(&admin).await.unwrap();
    let schema = format!("t_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("create schema {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    // `scripts/dev-db.sh` prints a URL with a query of its own (`?host=…`).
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

/// A public build of `project` at `commit` with one passing QED run. `meets` is what the worker
/// recorded of its counted kernels when it recorded the run; `None` for a run recorded before it
/// did.
async fn passing_build(pool: &PgPool, project: Uuid, commit: &str, meets: Option<bool>) {
    let build: Uuid = sqlx::query_scalar(
        "insert into builds (project_id, commit, toolchain) values ($1, $2, 'leanprover/lean4:v4.33.1')
         returning id",
    )
    .bind(project)
    .bind(commit)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into verifications (build_id, verifier_version, started_at, finished_at, result,
                                    attestation, attestation_sha256, kernels_meet_listing_rule)
         values ($1, 'test', now(), now(), 'pass', '{}', $2, $3)",
    )
    .bind(build)
    .bind(commit)
    .bind(meets)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn reserve_due_mints_project_dois_only_from_runs_that_list() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
        .execute(&pool)
        .await
        .unwrap();
    let project: Uuid = sqlx::query_scalar(
        "insert into projects (slug, source_id, name, repo_url)
         values ('demo', 's', 'Demo', 'https://github.com/o/demo') returning id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    // A run that meets the listing rule; one that took its library as given with no basis, or had
    // too few kernel families; and one recorded before the worker stored the rule.
    let (meets, lists_nothing, older) = ("a".repeat(40), "c".repeat(40), "d".repeat(40));
    passing_build(&pool, project, &meets, Some(true)).await;
    passing_build(&pool, project, &lists_nothing, Some(false)).await;
    passing_build(&pool, project, &older, None).await;

    let dois = DoiService::new(
        Arc::new(PgDoiStore::new(pool.clone())),
        Arc::new(MemoryRegistrar::new("10.82995")),
        ServiceConfig::default(),
    );
    assert_eq!(
        qed_worker::trust::reserve_due(&pool, &dois, Utc::now())
            .await
            .unwrap(),
        1
    );
    let reserved: Vec<String> = sqlx::query_scalar(
        "select subject from dois where entry_kind = 'project_version' and entry_id = $1
         order by subject collate \"C\"",
    )
    .bind(project)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(reserved, [meets]);
    // The next sweep finds nothing new: the other builds stay without a DOI.
    assert_eq!(
        qed_worker::trust::reserve_due(&pool, &dois, Utc::now())
            .await
            .unwrap(),
        0
    );
}
