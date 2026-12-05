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

async fn mcp_json(a: &App, method: &str, params: serde_json::Value) -> serde_json::Value {
    let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let r = a
        .req(
            "POST",
            "/mcp",
            &[
                ("content-type", "application/json"),
                ("accept", "application/json, text/event-stream"),
            ],
            Some(&body.to_string()),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{method}: {}", r.body);
    serde_json::from_str(&r.body).expect("json")
}

/// What each surface offers, with and without a checker: `check_lean` and search by meaning are
/// offered exactly when one is configured (AGT2-4).
#[tokio::test]
async fn what_is_offered_follows_what_is_configured() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = db.pool.clone();
    seed(&pool).await;
    let without = app_seeded(&pool, |st| st.pisa = qed_web::pisa::from_config(None)).await;
    let with = app_seeded(&pool, |_| {}).await;
    for (a, configured) in [(&without, false), (&with, true)] {
        let tools = mcp_json(a, "tools/list", serde_json::json!({})).await;
        let names: Vec<&str> = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(names.contains(&"check_lean"), configured, "{names:?}");
        let mcp_md = a.get("/mcp.md").await.body;
        assert_eq!(mcp_md.contains("check_lean"), configured, "{mcp_md}");
        let mcp_page = a.get("/mcp").await.body;
        assert_eq!(mcp_page.contains("check_lean"), configured, "/mcp");
        let api_md = a.get("/api.md").await.body;
        let check = api_md
            .lines()
            .find(|l| l.contains("/api/v1/check"))
            .expect("the check route is listed");
        assert_eq!(!check.contains("not available"), configured, "{check}");
        let llms = a.get("/llms.txt").await.body;
        assert_eq!(llms.contains("or meaning"), configured, "{llms}");
        let search = a.get("/search?q=prime").await.body;
        assert_eq!(
            search.contains("similar meaning"),
            configured,
            "search page"
        );
        let rest = a.req("GET", "/api/v1/theorems?q=prime", &[], None).await;
        let v: serde_json::Value = serde_json::from_str(&rest.body).expect("json");
        assert_eq!(
            v.get("similar_in_meaning").is_some(),
            configured,
            "REST: {}",
            rest.body
        );
        let s = mcp_json(
            a,
            "tools/call",
            serde_json::json!({"name": "search_theorems", "arguments": {"query": "prime"}}),
        )
        .await;
        assert_eq!(
            s["result"]["structuredContent"]
                .get("similar_in_meaning")
                .is_some(),
            configured,
            "MCP: {s}"
        );
    }
    let status = without.get("/status").await.body;
    assert!(status.contains("not configured"), "status page");
    // The guides say the same: no checker at launch, and no meaning search without one.
    let skill = include_str!("../../../skill/qed/SKILL.md");
    assert!(
        skill.contains("qedsquare.com\n   runs none at launch")
            || skill.contains("qedsquare.com runs none at launch")
    );
    assert!(!skill.contains("Find theorems by name, words or meaning"));
    db.drop().await;
}
