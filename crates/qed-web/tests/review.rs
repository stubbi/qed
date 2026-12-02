//! Checks for what the first review of the site found: search at scale, "has this been proved
//! already?", what agents get over REST and MCP, and the pages people follow a run or a project on.

mod common;

use std::collections::BTreeSet;

use axum::http::StatusCode;
use common::*;
use serde_json::Value;

fn json(r: &Resp) -> Value {
    serde_json::from_str(&r.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", r.body))
}

async fn mcp(a: &App, id: u32, method: &str, params: Value) -> Value {
    let body = serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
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
    json(&r)
}

async fn tool(a: &App, name: &str, args: Value) -> Value {
    let v = mcp(
        a,
        9,
        "tools/call",
        serde_json::json!({"name": name, "arguments": args}),
    )
    .await;
    v["result"].clone()
}

fn keys(v: &Value) -> BTreeSet<String> {
    v.as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default()
}

#[tokio::test]
async fn what_the_first_review_found() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;

    // UX-1: an exact name is found first even when thousands of theorems share its words.
    sqlx::query(
        "insert into theorems (project_id, name, slug, fields, latest_declaration_id, latest_verification_id,
                               status, first_verified_at, last_verified_at, search)
         select t.project_id, 'Zeta.prime_two_le_' || g, 'mathlib/Zeta.prime_two_le_' || g, t.fields,
                t.latest_declaration_id, t.latest_verification_id, t.status, t.first_verified_at,
                t.last_verified_at, t.search
         from theorems t, generate_series(1, 2500) g
         where t.slug = 'mathlib/Nat.Prime.two_le'",
    )
    .execute(&db.pool)
    .await
    .expect("insert look-alikes");
    qed_core::read::stats::refresh(&db.pool)
        .await
        .expect("refresh");
    let v = json(&a.get("/api/v1/theorems?q=Nat.Prime.two_le&limit=5").await);
    assert_eq!(
        v["items"][0]["name"], "Nat.Prime.two_le",
        "exact name not first: {v}"
    );
    let v = json(&a.get("/api/v1/theorems?q=two_le&limit=10").await);
    let names: Vec<&str> = v["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|i| i["name"].as_str())
        .collect();
    assert!(
        names.contains(&"Nat.Prime.two_le"),
        "a name's last part should find it: {names:?}"
    );
    let r = a.get("/search?q=Nat.Prime.two_le").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "one exact hit redirects");
    assert_eq!(
        r.headers["location"], "/t/mathlib/Nat.Prime.two_le",
        "redirect target"
    );
    let v = tool(
        &a,
        "search_theorems",
        serde_json::json!({"query": "Nat.Prime.two_le", "limit": 3}),
    )
    .await;
    assert_eq!(
        v["structuredContent"]["items"][0]["name"], "Nat.Prime.two_le",
        "MCP: {v}"
    );
    sqlx::query("delete from theorems where name like 'Zeta.prime_two_le_%'")
        .execute(&db.pool)
        .await
        .expect("delete look-alikes");
    qed_core::read::stats::refresh(&db.pool)
        .await
        .expect("refresh");

    db.drop().await;
}
