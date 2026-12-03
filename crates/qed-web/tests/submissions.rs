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
    assert!(
        page.contains("checked as a project") && page.contains("comparator.json"),
        "submit page"
    );
    db.drop().await;
}

/// A host whose only `lean-toolchain` sits in the directory `lean`.
struct InDirectory;

#[async_trait::async_trait]
impl qed_web::toolchain::RepoFiles for InDirectory {
    async fn lean_toolchain(&self, _repo: &str, _commit: &str, dir: Option<&str>) -> Toolchain {
        match dir {
            Some("lean") => Toolchain::Named(TOOLCHAIN.into()),
            _ => Toolchain::Missing,
        }
    }
}

/// A Lake project in a directory of its repository is submitted with that directory, through the
/// API, MCP and the form alike. The directory is part of the candidate and of its project, and the
/// toolchain is read from it; a directory outside the repository is refused before anything is
/// read.
#[tokio::test]
async fn a_project_in_a_directory_is_submitted_with_its_path() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = db.pool.clone();
    seed(&pool).await;
    let a = app_seeded(&pool, |st| st.repo_files = Arc::new(InDirectory)).await;
    let repo = "https://github.com/example-owner/monorepo";
    let post = |body: String| {
        let a = &a;
        async move {
            let r = a
                .req(
                    "POST",
                    "/api/v1/submissions",
                    &[("content-type", "application/json")],
                    Some(&body),
                )
                .await;
            let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
            (r.status, v)
        }
    };
    let (s, v) = post(format!(
        r#"{{"kind":"repository","repository":"{repo}","commit":"{COMMIT}","path":"lean/"}}"#
    ))
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    let (external_id, spec, key, name): (String, serde_json::Value, String, String) =
        sqlx::query_as(
            "select c.external_id, c.payload->'spec', p.repo_key, p.name
             from candidates c join projects p on p.id = c.project_id
             where c.external_id like $1",
        )
        .bind(format!("{repo}@%"))
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(external_id, format!("{repo}@{COMMIT}:lean"));
    assert_eq!(spec["path"], "lean");
    assert_eq!(spec["external_id"], external_id.as_str());
    assert_eq!(key, "github.com/example-owner/monorepo//lean");
    assert_eq!(name, "example-owner/monorepo/lean");

    for (path, field, code) in [
        ("../etc", "path", "invalid_path"),
        ("lean/../..", "path", "invalid_path"),
        (".git", "path", "invalid_path"),
        ("docs", "path", "no_toolchain"),
    ] {
        let (s, v) = post(format!(
            r#"{{"kind":"repository","repository":"{repo}","commit":"{COMMIT}","path":"{path}"}}"#
        ))
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{path}: {v}");
        assert_eq!(v["error"]["fields"][0]["field"], field, "{path}: {v}");
        assert_eq!(v["error"]["fields"][0]["code"], code, "{path}: {v}");
    }
    // Without the directory, this repository has no lean-toolchain at its root.
    let (s, v) = post(format!(
        r#"{{"kind":"repository","repository":"{repo}","commit":"{COMMIT}"}}"#
    ))
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    let next = v["error"]["fields"][0]["next"].as_str().unwrap_or_default();
    assert!(next.contains("path"), "{next}");

    // MCP takes the same argument and joins the same candidate.
    let mcp = a
        .req(
            "POST",
            "/mcp",
            &[
                ("content-type", "application/json"),
                ("accept", "application/json, text/event-stream"),
            ],
            Some(&format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"submit_repository","arguments":{{"repository":"{repo}","commit":"{COMMIT}","path":"lean"}}}}}}"#
            )),
        )
        .await;
    let body = mcp.body.replace("\\\"", "\"");
    assert!(body.contains(r#""already_submitted":true"#), "{}", mcp.body);

    // The form sends it too, and a refused directory is shown on its own field.
    let form = a
        .req(
            "POST",
            "/submit",
            &[("content-type", "application/x-www-form-urlencoded")],
            Some(&format!(
                "kind=repository&repository={}&commit={COMMIT}&path=..%2Fx",
                repo.replace(':', "%3A").replace('/', "%2F")
            )),
        )
        .await;
    assert_eq!(form.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(form.body.contains(r#"id="path-err""#), "{}", form.body);
    assert!(form.body.contains(r#"aria-invalid="true""#));
    let n: i64 = sqlx::query_scalar("select count(*) from candidates where external_id like $1")
        .bind(format!("{repo}@%"))
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 1, "only the accepted directory is queued");
    db.drop().await;
}
