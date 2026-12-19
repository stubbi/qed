//! IndexNow (AGENTS.md, Search and agents; migration 0444): each listed theorem page goes to
//! IndexNow once, and again only when its status or verification changes.

mod common;

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::routing::post;
use qed_web::seo::send_changed_round;

/// A stand-in for the IndexNow endpoint that keeps every body it was sent.
async fn fake_indexnow() -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
    let got = Arc::new(Mutex::new(Vec::new()));
    let keep = got.clone();
    let app = Router::new().route(
        "/IndexNow",
        post(move |axum::Json(b): axum::Json<serde_json::Value>| {
            let keep = keep.clone();
            async move {
                keep.lock().expect("lock").push(b);
                axum::http::StatusCode::OK
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/IndexNow"), got)
}

#[tokio::test]
async fn a_listing_is_sent_once_and_a_change_again() {
    let Some(db) = common::fresh_db().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    common::seed(&db.pool).await;
    let (endpoint, got) = fake_indexnow().await;
    let mut cfg = qed_web::config::Config::for_tests("unused");
    cfg.indexnow_enabled = true;
    cfg.indexnow_endpoint = endpoint;
    let st = Arc::new(qed_web::state::AppState::new(
        common::web_pool(&db.pool).await,
        cfg,
    ));

    let listed: i64 =
        sqlx::query_scalar("select count(*) from theorems where first_verified_at is not null")
            .fetch_one(&db.pool)
            .await
            .expect("count");
    assert!(listed > 0, "the fixtures list theorems");
    let sent = send_changed_round(&st, 0).await.expect("round");
    assert_eq!(sent, Some(listed as usize));
    {
        let got = got.lock().expect("lock");
        assert_eq!(got.len(), 1, "one request for the first round");
        let b = &got[0];
        assert_eq!(b["host"], "qedsquare.com");
        assert_eq!(b["key"], "0123456789abcdef0123456789abcdef");
        assert_eq!(
            b["keyLocation"],
            "https://qedsquare.com/0123456789abcdef0123456789abcdef.txt"
        );
        let urls = b["urlList"].as_array().expect("urlList");
        assert_eq!(urls.len() as i64, listed);
        assert!(
            urls.iter()
                .any(|u| u == "https://qedsquare.com/t/mathlib/Nat.exists_infinite_primes"),
            "{urls:?}"
        );
    }

    // Nothing changed: no request.
    assert_eq!(send_changed_round(&st, 0).await.expect("round"), Some(0));
    assert_eq!(got.lock().expect("lock").len(), 1);

    // A status change sends that page alone.
    sqlx::query(
        "update theorems set status = 'conditional'
          where slug = 'mathlib/Nat.exists_infinite_primes'",
    )
    .execute(&db.pool)
    .await
    .expect("update");
    assert_eq!(send_changed_round(&st, 0).await.expect("round"), Some(1));
    let got = got.lock().expect("lock");
    assert_eq!(got.len(), 2);
    assert_eq!(
        got[1]["urlList"],
        serde_json::json!(["https://qedsquare.com/t/mathlib/Nat.exists_infinite_primes"])
    );
}
