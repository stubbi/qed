//! A submitted repository gets its own project, named from its host, owner and repository. It can
//! never take another project's name, URL or page. Needs `DATABASE_URL`; skipped without it.

mod common;

use axum::http::StatusCode;
use common::{app, fresh_db};

async fn submit(a: &common::App, repo: &str) -> serde_json::Value {
    let body = serde_json::json!({"kind": "repository", "repository": repo,
        "commit": "0123456789abcdef0123456789abcdef01234567"})
    .to_string();
    let r = a
        .req(
            "POST",
            "/api/v1/submissions",
            &[("content-type", "application/json")],
            Some(&body),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{repo}: {}", r.body);
    serde_json::from_str(&r.body).expect("json")
}

#[tokio::test]
async fn a_submission_named_like_a_project_gets_a_project_of_its_own() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let a = app(&db.pool).await;
    let project = |slug: &'static str| {
        let pool = db.pool.clone();
        async move {
            sqlx::query_as::<_, (uuid::Uuid, String, Option<String>)>(
                "select id, name, repo_url from projects where slug = $1",
            )
            .bind(slug)
            .fetch_optional(&pool)
            .await
            .expect("query")
        }
    };
    let of_candidate = |id: String| {
        let pool = db.pool.clone();
        async move {
            sqlx::query_as::<_, (uuid::Uuid, String)>(
                "select p.id, p.slug from candidates c join projects p on p.id = c.project_id where c.id = $1::uuid",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("query")
        }
    };
    let mathlib = project("mathlib")
        .await
        .expect("the seeded Mathlib project");
    let page = a.get("/p/mathlib").await;

    for (repo, slug) in [
        ("https://github.com/anyone/mathlib", "anyone.mathlib"),
        (
            "https://github.com/leanprover/community-mathlib4",
            "leanprover.community-mathlib4",
        ),
    ] {
        let v = submit(&a, repo).await;
        let (id, s) = of_candidate(v["candidate_id"].as_str().expect("id").into()).await;
        assert_ne!(id, mathlib.0, "{repo} joined Mathlib's project");
        assert_eq!(s, slug);
    }
    assert_eq!(project("mathlib").await.expect("still there"), mathlib);
    assert_eq!(a.get("/p/mathlib").await.body, page.body);

    // Mathlib's own repository, however its URL is written, is Mathlib's project.
    let v = submit(&a, "https://github.com/LeanProver-Community/Mathlib4.git").await;
    let (id, s) = of_candidate(v["candidate_id"].as_str().expect("id").into()).await;
    assert_eq!((id, s.as_str()), (mathlib.0, "mathlib"));
    assert_eq!(project("mathlib").await.expect("still there"), mathlib);
    db.drop().await;
}
