//! A project run asks its fetch step about the commits the project's listed public theorems rest
//! on, and about nothing else (issue 6, review 2). Needs `DATABASE_URL`; skipped without it.

use qed_verify::spec::Spec;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

/// A pool on a schema of its own, and the schema's name, for [`drop_schema`].
async fn pool() -> Option<(PgPool, String)> {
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
    let sep = if url.contains('?') { '&' } else { '?' };
    let pool = qed_core::db::connect(
        &format!("{url}{sep}options=-csearch_path%3D{schema},public"),
        4,
        60_000,
    )
    .await
    .unwrap();
    qed_core::db::migrate(&pool).await.unwrap();
    Some((pool, schema))
}

/// Drop the test's schema, so that runs leave nothing behind.
async fn drop_schema(pool: &PgPool, schema: &str) {
    pool.close().await;
    let url = std::env::var("DATABASE_URL").unwrap();
    let admin = qed_core::db::connect(&url, 1, 60_000).await.unwrap();
    sqlx::query(&format!("drop schema {schema} cascade"))
        .execute(&admin)
        .await
        .unwrap();
}

/// A commit as a full hash: `n` repeated.
fn commit(n: u32) -> String {
    format!("{n:040x}")
}

/// A theorem of the project that rests on a passing run at `commit`, `days` ago.
#[allow(clippy::too_many_arguments)]
async fn theorem(
    pool: &PgPool,
    project: Uuid,
    name: &str,
    commit: &str,
    days: i32,
    status: &str,
    run_visibility: &str,
    theorem_visibility: &str,
) {
    let build: Uuid = sqlx::query_scalar(
        "insert into builds (project_id, commit, toolchain) values ($1, $2, 'leanprover/lean4:v4.36.0')
         returning id",
    )
    .bind(project)
    .bind(commit)
    .fetch_one(pool)
    .await
    .unwrap();
    let run: Uuid = sqlx::query_scalar(
        "insert into verifications (build_id, verifier_version, started_at, finished_at, result,
                                    attestation, attestation_sha256, visibility)
         values ($1, 'test', now() - make_interval(days => $2), now() - make_interval(days => $2),
                 'pass', '{}', md5(random()::text), $3)
         returning id",
    )
    .bind(build)
    .bind(days)
    .bind(run_visibility)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into theorems (project_id, name, slug, status, latest_verification_id, visibility)
         values ($1, $2, 'p/' || $2, $3, $4, $5)",
    )
    .bind(project)
    .bind(name)
    .bind(status)
    .bind(run)
    .bind(theorem_visibility)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_project_run_asks_about_the_commits_of_listed_public_theorems_only() {
    let Some((pool, schema)) = pool().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
        .execute(&pool)
        .await
        .unwrap();
    let project: Uuid = sqlx::query_scalar(
        "insert into projects (slug, name, source_id) values ('p', 'p', 's') returning id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let own = commit(1);
    theorem(
        &pool, project, "A.own", &own, 1, "verified", "public", "public",
    )
    .await;
    theorem(
        &pool,
        project,
        "A.old",
        &commit(2),
        9,
        "verified",
        "public",
        "public",
    )
    .await;
    theorem(
        &pool,
        project,
        "A.newer",
        &commit(3),
        2,
        "conditional",
        "public",
        "public",
    )
    .await;
    theorem(
        &pool,
        project,
        "A.secret_run",
        &commit(4),
        1,
        "verified",
        "private",
        "public",
    )
    .await;
    theorem(
        &pool,
        project,
        "A.secret",
        &commit(5),
        1,
        "verified",
        "public",
        "private",
    )
    .await;
    theorem(
        &pool,
        project,
        "A.failed",
        &commit(6),
        1,
        "failed",
        "public",
        "public",
    )
    .await;
    let payload = json!({"spec": {"kind": "project", "source": "s", "external_id": "p@1",
                                   "repo": "https://example.org/p", "commit": own}});
    let Spec::Project(p) = qed_worker::verify::spec_for(&pool, &payload, Some(project))
        .await
        .unwrap()
    else {
        panic!("a project spec")
    };
    assert_eq!(
        p.ancestry,
        [commit(3), commit(2)],
        "listed public theorems on public runs, newest first, not the run's own commit"
    );
    // No project, no question.
    let Spec::Project(p) = qed_worker::verify::spec_for(&pool, &payload, None)
        .await
        .unwrap()
    else {
        panic!("a project spec")
    };
    assert!(p.ancestry.is_empty());
    // At most 64, the most recently run first.
    for i in 0..70 {
        theorem(
            &pool,
            project,
            &format!("B.t{i}"),
            &commit(100 + i),
            10 + i as i32,
            "verified",
            "public",
            "public",
        )
        .await;
    }
    let Spec::Project(p) = qed_worker::verify::spec_for(&pool, &payload, Some(project))
        .await
        .unwrap()
    else {
        panic!("a project spec")
    };
    assert_eq!(p.ancestry.len(), qed_verify::spec::MAX_ANCESTRY);
    assert_eq!(p.ancestry[..2], [commit(3), commit(2)]);
    assert!(
        !p.ancestry.contains(&commit(169)),
        "the oldest are left out"
    );
    drop_schema(&pool, &schema).await;
}
