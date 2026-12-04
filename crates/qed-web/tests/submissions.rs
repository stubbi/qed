//! Earlier repository submissions remain readable after the cutover to Lean uploads.

mod common;

use axum::http::{StatusCode, header};
use common::{app, fresh_db};
use serde_json::{Value, json};

#[tokio::test]
async fn repository_urls_can_no_longer_queue_verifications() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let counts = "select (select count(*) from candidates), (select count(*) from jobs),
                         (select count(*) from submissions)";
    let before: (i64, i64, i64) = sqlx::query_as(counts).fetch_one(&db.pool).await.unwrap();

    let page = a.get("/submit").await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("href=\"/workspace\""));
    assert!(!page.body.contains("name=\"repository\""));

    let web = a
        .req(
            "POST",
            "/submit",
            &[("content-type", "application/x-www-form-urlencoded")],
            Some("kind=repository&repository=https%3A%2F%2Fgithub.com%2Fexample%2Fproofs&commit=0123456789abcdef0123456789abcdef01234567"),
        )
        .await;
    assert_eq!(web.status, StatusCode::SEE_OTHER);
    assert_eq!(web.headers[header::LOCATION], "/workspace");

    let args = json!({
        "repository": "https://github.com/example/proofs",
        "commit": "0123456789abcdef0123456789abcdef01234567",
    });
    let body = json!({
        "kind": "repository",
        "repository": args["repository"],
        "commit": args["commit"],
    });
    let api = a
        .req(
            "POST",
            "/api/v1/submissions",
            &[("content-type", "application/json")],
            Some(&body.to_string()),
        )
        .await;
    assert_eq!(api.status, StatusCode::GONE);
    let api: Value = serde_json::from_str(&api.body).expect("json");
    assert_eq!(api["error"]["code"], "submission_retired");
    assert!(api["error"]["next"].as_str().unwrap().contains("qed push"));

    let headers = [
        ("content-type", "application/json"),
        ("accept", "application/json, text/event-stream"),
    ];
    let tools = a
        .req(
            "POST",
            "/mcp",
            &headers,
            Some(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#),
        )
        .await;
    assert_eq!(tools.status, StatusCode::OK);
    assert!(!tools.body.contains("submit_repository"));
    assert!(!tools.body.contains("submit_pair"));
    assert!(tools.body.contains("get_submission"));

    for name in ["submit_repository", "submit_pair"] {
        let body = json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": name, "arguments": args},
        });
        let call = a
            .req("POST", "/mcp", &headers, Some(&body.to_string()))
            .await;
        let call: Value = serde_json::from_str(&call.body).expect("json-rpc");
        assert_eq!(call["result"]["isError"], true);
        assert_eq!(
            call["result"]["structuredContent"]["error"]["code"],
            "submission_retired"
        );
    }

    let after: (i64, i64, i64) = sqlx::query_as(counts).fetch_one(&db.pool).await.unwrap();
    assert_eq!(after, before);
    db.drop().await;
}
