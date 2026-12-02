//! Without `QED_PISA_URL` there is no Lean checker. A check then answers `not_available` with a
//! next step, over the API and MCP, and never says a file was proved.

mod common;

use std::sync::Arc;

use axum::http::StatusCode;
use common::*;
use qed_web::config::Config;
use qed_web::state::AppState;

fn app_without_checker() -> App {
    // The check routes never reach the database, so a pool that never connects is enough.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://nobody@127.0.0.1:9/none")
        .expect("a lazy pool");
    let st = Arc::new(AppState::new(
        pool,
        Config::for_tests("unused"),
        qed_web::pisa::from_config(None),
    ));
    App {
        router: qed_web::app(st),
    }
}

#[tokio::test]
async fn a_false_theorem_is_never_proved_without_a_checker() {
    let a = app_without_checker();
    let r = a
        .req(
            "POST",
            "/api/v1/check",
            &[("content-type", "application/json")],
            Some(r#"{"code":"theorem false_thing : 1 = 2 := rfl"}"#),
        )
        .await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.body);
    let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(v["error"]["code"], "not_available", "{v}");
    assert!(
        v["error"]["next"]
            .as_str()
            .is_some_and(|n| n.contains("submit")),
        "{v}"
    );
    for word in ["proved", "\"ok\"", "PISA checked"] {
        assert!(!r.body.contains(word), "{word} in {}", r.body);
    }

    let mcp = |body: &'static str| {
        a.req(
            "POST",
            "/mcp",
            &[
                ("content-type", "application/json"),
                ("accept", "application/json, text/event-stream"),
                ("mcp-protocol-version", "2025-06-18"),
            ],
            Some(body),
        )
    };
    let r = mcp(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = mcp(r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"check_lean","arguments":{"code":"theorem false_thing : 1 = 2 := rfl"}}}"#).await;
    let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(v["result"]["isError"], true, "{v}");
    assert_eq!(
        v["result"]["structuredContent"]["error"]["code"], "not_available",
        "{v}"
    );
    assert!(!r.body.contains("proved"), "{}", r.body);
}
