//! Submitting a repository: its `lean-toolchain` at the commit decides whether QED can check it,
//! the worker gets the toolchain, and a submission that was skipped is tried again when it is sent
//! again. Needs `DATABASE_URL`, like the other database tests.

mod common;

use std::sync::Arc;

use axum::http::StatusCode;
use common::*;
use qed_web::toolchain::Toolchain;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

async fn submit(a: &App, repo: &str) -> (StatusCode, serde_json::Value) {
    let body = format!(r#"{{"kind":"repository","repository":"{repo}","commit":"{COMMIT}"}}"#);
    let r = a
        .req(
            "POST",
            "/api/v1/submissions",
            &[("content-type", "application/json")],
            Some(&body),
        )
        .await;
    (r.status, serde_json::from_str(&r.body).expect("json"))
}

#[tokio::test]
async fn a_repository_is_checked_against_its_lean_toolchain() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = db.pool.clone();
    seed(&pool).await;
    for (answer, status, code) in [
        (
            Toolchain::Named("leanprover/lean4:v4.20.0".into()),
            StatusCode::UNPROCESSABLE_ENTITY,
            "unsupported_toolchain",
        ),
        (
            Toolchain::Missing,
            StatusCode::UNPROCESSABLE_ENTITY,
            "no_toolchain",
        ),
        (
            Toolchain::Unreachable("timed out".into()),
            StatusCode::SERVICE_UNAVAILABLE,
            "unreachable",
        ),
    ] {
        let a = app_seeded(&pool, |st| st.repo_files = Arc::new(FakeRepoFiles(answer))).await;
        let (s, v) = submit(&a, "https://github.com/example-owner/old-lean").await;
        assert_eq!(s, status, "{v}");
        assert_eq!(v["error"]["fields"][0]["code"], code, "{v}");
        assert!(v["error"]["next"].as_str().is_some_and(|n| !n.is_empty()));
        if code == "unsupported_toolchain" {
            let m = v["error"]["message"].as_str().unwrap_or_default();
            assert!(m.contains("v4.20.0") && m.contains(TOOLCHAIN), "{m}");
        }
    }
    let n: i64 = sqlx::query_scalar(
        "select count(*) from candidates where external_id like 'https://github.com/example-owner/old-lean@%'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(n, 0, "nothing refused is queued");

    // A supported toolchain is queued with it, for the worker to choose its environment.
    let a = app_seeded(&pool, |_| {}).await;
    let (s, v) = submit(&a, "https://github.com/example-owner/lean-demo").await;
    assert!(s.is_success(), "{s} {v}");
    let (cand, toolchain): (uuid::Uuid, Option<String>) = sqlx::query_as(
        "select id, payload->>'toolchain' from candidates
         where external_id like 'https://github.com/example-owner/lean-demo@%'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(toolchain.as_deref(), Some(TOOLCHAIN));
    // Its place in the queue is shown while it waits.
    let sid = v["submission_id"].as_str().unwrap().to_string();
    let r = a.get(&format!("/api/v1/submissions/{sid}")).await;
    let w: serde_json::Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(w["state"], "queued", "{w}");
    assert!(w["queue_position"].as_i64().is_some_and(|p| p >= 1), "{w}");

    // The worker skipped it; sending it again queues a new attempt.
    sqlx::query("update candidates set state = 'skipped', reason = 'no environment' where id = $1")
        .bind(cand)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("update jobs set state = 'done' where payload->>'candidate' = $1")
        .bind(cand.to_string())
        .execute(&pool)
        .await
        .unwrap();
    let (s, v) = submit(&a, "https://github.com/example-owner/lean-demo").await;
    assert!(s.is_success(), "{s} {v}");
    assert_eq!(v["already_submitted"], true);
    assert_eq!(v["state"], "queued");
    let queued: i64 = sqlx::query_scalar(
        "select count(*) from jobs where state = 'queued' and payload->>'candidate' = $1",
    )
    .bind(cand.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(queued, 1, "a new attempt is queued");

    // A submission with a verdict is not run again.
    sqlx::query("update candidates set state = 'verified' where id = $1")
        .bind(cand)
        .execute(&pool)
        .await
        .unwrap();
    let (_, v) = submit(&a, "https://github.com/example-owner/lean-demo").await;
    assert_eq!(v["state"], "verified");
    db.drop().await;
}

/// A challenge and a solution sent as text are refused, and the advice never suggests that a
/// repository build compares a solution with a challenge (SEO2-5).
#[tokio::test]
async fn the_pair_refusal_says_what_a_repository_check_does() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let r = a
        .req(
            "POST",
            "/api/v1/submissions",
            &[("content-type", "application/json")],
            Some(r#"{"kind":"pair","challenge":"theorem main : 1 = 1 := sorry","solution":"theorem main : 1 = 1 := rfl"}"#),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(v["error"]["code"], "not_supported");
    let next = v["error"]["next"].as_str().unwrap();
    assert!(next.contains("checked as a project"), "{next}");
    let page = a.get("/submit").await.body;
    let mcp = a
        .req(
            "POST",
            "/mcp",
            &[
                ("content-type", "application/json"),
                ("accept", "application/json, text/event-stream"),
            ],
            Some(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#),
        )
        .await
        .body;
    for (surface, text) in [
        ("REST", r.body.as_str()),
        ("page", page.as_str()),
        ("MCP", mcp.as_str()),
        ("skill", include_str!("../../../skill/qed/SKILL.md")),
        ("docs/api.md", include_str!("../../../docs/api.md")),
    ] {
        let lower = text.to_lowercase();
        assert!(!lower.contains("push both files"), "{surface}");
    }
    assert!(page.contains("No challenge is compared."), "submit page");
    db.drop().await;
}
