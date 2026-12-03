//! What QED answers when the database stops a statement. A search that can be narrowed and ran
//! past the statement timeout answers `timeout` with how to narrow it, and no retry advice.
//! Everything else the database stops answers `unavailable` with `Retry-After`: a list with
//! nothing to narrow, a theorem, a page, and every wait for a lock past the lock timeout. Each
//! kind is counted apart. A lock held on `theorems` makes the site's statements wait: past a
//! short statement timeout on one pool, past a short lock timeout on the other. Needs
//! `DATABASE_URL`.

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{Value, json};

/// A pool on the test's database with these limits, and the seeded app on it.
async fn app_on(db: &Db, statement_ms: u64, lock_ms: u64) -> App {
    let mut url = url::Url::parse(&db.admin).expect("DATABASE_URL is a URL");
    url.set_path(&format!("/{}", db.name));
    let pool = qed_core::db::connect_with(url.as_str(), 4, 10, statement_ms, lock_ms)
        .await
        .expect("a pool with short limits");
    app_seeded(&pool, |st| {
        st.cfg.statement_timeout_ms = statement_ms;
        st.cfg.lock_timeout_ms = lock_ms;
    })
    .await
}

async fn mcp_call(a: &App, tool: &str, args: Value) -> Value {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": tool, "arguments": args}});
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
    v["result"]["structuredContent"]["error"].clone()
}

/// An answer that says to come back in a minute: `unavailable`, `Retry-After`, and no advice to
/// narrow anything.
fn busy(r: &Resp, what: &str) {
    assert_eq!(
        r.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{what}: {}",
        r.body
    );
    assert_eq!(
        r.headers.get("retry-after").map(|v| v.to_str().unwrap()),
        Some("60"),
        "{what}"
    );
    assert!(!r.body.contains("Narrow it"), "{what}: {}", r.body);
    assert!(!r.body.contains("search took too long"), "{what}");
}

#[tokio::test]
async fn a_stopped_statement_is_answered_by_what_can_help() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    // Statements stop after 300 ms; a lock wait is not stopped sooner.
    let a = app_on(&db, 300, 0).await;
    let mut lock = db.pool.begin().await.expect("tx");
    sqlx::query("lock table theorems in access exclusive mode")
        .execute(&mut *lock)
        .await
        .expect("lock");
    let (api_before, page_before) = qed_web::metrics::statement_timeouts();

    // A search with something to narrow: how to narrow it, with the pool's own limit.
    let r = a.get("/api/v1/theorems?mentions=Real.pi&limit=1").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert!(r.headers.get("retry-after").is_none(), "no retry advice");
    let e: Value = serde_json::from_str(&r.body).expect("json");
    let e = &e["error"];
    assert_eq!(e["code"], "timeout", "{e}");
    assert_eq!(e["message"], "QED stopped this search after 300 ms.", "{e}");
    assert_eq!(
        e["next"],
        "Narrow it: pass project, pass field or name a rarer constant in mentions. Sent again unchanged, it will likely take as long.",
        "{e}"
    );
    let r = a
        .get("/api/v1/theorems?q=prime&project=mathlib&field=mathematics")
        .await;
    let e: Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(
        e["error"]["next"],
        "Narrow it: add a word to q. Sent again unchanged, it will likely take as long.",
        "{e}"
    );
    let e = mcp_call(&a, "search_theorems", json!({"mentions": ["Real.pi"]})).await;
    assert_eq!(e["code"], "timeout", "{e}");
    assert!(
        e["next"]
            .as_str()
            .unwrap()
            .starts_with("Narrow it: pass project, pass field or name a rarer constant"),
        "{e}"
    );
    let r = a.get("/search?q=&mentions=Real.pi").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("This search took too long"), "{}", r.body);
    assert!(r.body.contains("use a rarer constant"), "{}", r.body);

    // A list with nothing to narrow, a theorem, its tool and other pages: come back later.
    busy(&a.get("/api/v1/theorems").await, "a plain list");
    busy(
        &a.get("/api/v1/theorems/mathlib/Nat.Prime.two_le").await,
        "a theorem",
    );
    let e = mcp_call(
        &a,
        "get_theorem",
        json!({"project": "mathlib", "name": "Nat.Prime.two_le"}),
    )
    .await;
    assert_eq!(e["code"], "unavailable", "{e}");
    assert_eq!(e["next"], "Call the tool again in a minute.", "{e}");
    let r = a.get("/t/mathlib/Nat.Prime.two_le").await;
    busy(&r, "a theorem page");
    assert!(
        r.body.contains("The registry database is busy"),
        "{}",
        r.body
    );
    busy(&a.get("/").await, "the home page");

    let (api, page) = qed_web::metrics::statement_timeouts();
    assert!(
        api >= api_before + 5 && page >= page_before + 3,
        "{api} {page}"
    );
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

/// A statement that waits for a lock past the lock timeout, as during a migration, is busy:
/// a search too, since narrowing it would not help.
#[tokio::test]
async fn a_lock_wait_is_busy_not_costly() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let a = app_on(&db, 10_000, 100).await;
    let mut lock = db.pool.begin().await.expect("tx");
    sqlx::query("lock table theorems in access exclusive mode")
        .execute(&mut *lock)
        .await
        .expect("lock");
    let (locks_api, locks_page) = qed_web::metrics::lock_timeouts();

    for uri in [
        "/api/v1/theorems?mentions=Real.pi",
        "/api/v1/theorems/mathlib/Nat.Prime.two_le",
    ] {
        let r = a.get(uri).await;
        busy(&r, uri);
        let e: Value = serde_json::from_str(&r.body).expect("json");
        assert_eq!(e["error"]["code"], "unavailable", "{uri}");
        assert!(
            e["error"]["message"]
                .as_str()
                .unwrap()
                .contains("waited too long for a table another task holds"),
            "{uri}: {e}"
        );
    }
    let e = mcp_call(&a, "search_theorems", json!({"mentions": ["Real.pi"]})).await;
    assert_eq!(e["code"], "unavailable", "{e}");
    let r = a.get("/search?q=&mentions=Real.pi").await;
    busy(&r, "the search page");
    assert!(
        r.body
            .contains("waited too long for a table another task holds"),
        "{}",
        r.body
    );

    let (api, page) = qed_web::metrics::lock_timeouts();
    assert!(api >= locks_api + 3 && page > locks_page, "{api} {page}");
    lock.rollback().await.expect("unlock");
    let r = a.get("/metrics").await;
    assert!(
        r.body.contains("qed_lock_timeouts_total{surface=\"page\"}"),
        "{}",
        r.body
    );
    db.drop().await;
}
