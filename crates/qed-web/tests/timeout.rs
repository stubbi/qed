//! A query the database stops at the statement timeout answers `timeout`, says to narrow the
//! search, and never says the database did not answer or to send it again in a minute; it is
//! counted. A lock held on `theorems` makes the site's statement wait past a short timeout.
//! Needs `DATABASE_URL`.

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{Value, json};

#[tokio::test]
async fn a_stopped_query_says_to_narrow_the_search() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let mut url = url::Url::parse(&db.admin).expect("DATABASE_URL is a URL");
    url.set_path(&format!("/{}", db.name));
    let slow = qed_core::db::connect(url.as_str(), 4, 300)
        .await
        .expect("a pool with a 300 ms statement timeout");
    let a = app_seeded(&slow, |_| {}).await;
    let mut lock = db.pool.begin().await.expect("tx");
    sqlx::query("lock table theorems in access exclusive mode")
        .execute(&mut *lock)
        .await
        .expect("lock");
    let (api_before, page_before) = qed_web::metrics::statement_timeouts();

    let r = a.get("/api/v1/theorems?mentions=Real.pi&limit=1").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert!(r.headers.get("retry-after").is_none(), "no retry advice");
    let e: Value = serde_json::from_str(&r.body).expect("json");
    let e = &e["error"];
    assert_eq!(e["code"], "timeout", "{e}");
    assert!(
        e["message"].as_str().unwrap().contains("longer than 10 s"),
        "{e}"
    );
    assert!(e["next"].as_str().unwrap().starts_with("Narrow it"), "{e}");
    assert!(
        !r.body.contains("did not answer") && !r.body.contains("in a minute"),
        "{e}"
    );

    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "search_theorems", "arguments": {"mentions": ["Real.pi"]}}});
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
    let v: Value = serde_json::from_str(&r.body).expect("json");
    let e = &v["result"]["structuredContent"]["error"];
    assert_eq!(e["code"], "timeout", "{v}");
    assert!(e["next"].as_str().unwrap().contains("mentions"), "{e}");

    let r = a.get("/search?q=&mentions=Real.pi").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("This search took too long"), "{}", r.body);
    assert!(!r.body.contains("did not answer"));

    let (api, page) = qed_web::metrics::statement_timeouts();
    assert!(api >= api_before + 2 && page > page_before, "{api} {page}");
    lock.rollback().await.expect("unlock");
    let r = a.get("/metrics").await;
    assert!(
        r.body
            .contains("qed_statement_timeouts_total{surface=\"api\"}"),
        "{}",
        r.body
    );
    db.drop().await;
}
