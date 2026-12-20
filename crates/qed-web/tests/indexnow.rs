//! IndexNow (AGENTS.md, Search and agents; migration 0444): a theorem page goes to IndexNow when
//! its status or visibility changes, and a private page never does.

mod common;

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::StatusCode;
use axum::routing::post;
use qed_web::seo::{RoundFailed, send_changed_round};

/// A stand-in for the IndexNow endpoint that keeps every body it was sent and answers `answer`.
async fn fake_indexnow(
    answer: Arc<Mutex<StatusCode>>,
) -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
    let got = Arc::new(Mutex::new(Vec::new()));
    let keep = got.clone();
    let app = Router::new().route(
        "/IndexNow",
        post(move |axum::Json(b): axum::Json<serde_json::Value>| {
            let keep = keep.clone();
            let answer = answer.clone();
            async move {
                keep.lock().expect("lock").push(b);
                *answer.lock().expect("lock")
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
async fn changed_public_pages_are_sent_and_private_ones_never() {
    let Some(db) = common::fresh_db().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    common::seed(&db.pool).await;
    // The seed queued every fixture; start from an empty queue.
    sqlx::query("delete from indexnow_queue")
        .execute(&db.pool)
        .await
        .expect("empty the queue");
    let answer = Arc::new(Mutex::new(StatusCode::OK));
    let (endpoint, got) = fake_indexnow(answer.clone()).await;
    let mut cfg = qed_web::config::Config::for_tests("unused");
    cfg.indexnow_enabled = true;
    cfg.indexnow_endpoint = endpoint;
    let st = Arc::new(qed_web::state::AppState::new(
        common::web_pool(&db.pool).await,
        cfg,
    ));

    // Nothing changed: no request.
    assert_eq!(send_changed_round(&st).await.expect("round"), (0, 0));
    assert!(got.lock().expect("lock").is_empty());

    // A status change sends that page alone, with this site's host and key.
    let page = "https://qedsquare.com/leanprover-community/mathlib4/Nat.exists_infinite_primes";
    sqlx::query(
        "update theorems set status = 'conditional'
          where slug = 'mathlib/Nat.exists_infinite_primes'",
    )
    .execute(&db.pool)
    .await
    .expect("update");
    assert_eq!(send_changed_round(&st).await.expect("round"), (1, 1));
    {
        let got = got.lock().expect("lock");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["host"], "qedsquare.com");
        assert_eq!(got[0]["key"], "0123456789abcdef0123456789abcdef");
        assert_eq!(
            got[0]["keyLocation"],
            "https://qedsquare.com/0123456789abcdef0123456789abcdef.txt"
        );
        assert_eq!(got[0]["urlList"], serde_json::json!([page]));
    }

    // A theorem that turns private is handled without a request: its name stays in QED.
    sqlx::query(
        "update theorems set visibility = 'private'
          where slug = 'mathlib/Nat.exists_infinite_primes'",
    )
    .execute(&db.pool)
    .await
    .expect("update");
    assert_eq!(send_changed_round(&st).await.expect("round"), (0, 1));
    assert_eq!(got.lock().expect("lock").len(), 1);

    // When IndexNow refuses, the page stays queued and goes out once the claim has run out.
    sqlx::query(
        "update theorems set visibility = 'public'
          where slug = 'mathlib/Nat.exists_infinite_primes'",
    )
    .execute(&db.pool)
    .await
    .expect("update");
    *answer.lock().expect("lock") = StatusCode::INTERNAL_SERVER_ERROR;
    assert!(matches!(
        send_changed_round(&st).await,
        Err(RoundFailed::Refused(_))
    ));
    sqlx::query("update indexnow_queue set claimed_until = now() - interval '1 second'")
        .execute(&db.pool)
        .await
        .expect("end the claim");
    *answer.lock().expect("lock") = StatusCode::OK;
    assert_eq!(send_changed_round(&st).await.expect("round"), (1, 1));
    let got = got.lock().expect("lock");
    assert_eq!(got.len(), 3);
    assert_eq!(got[2]["urlList"], serde_json::json!([page]));
}
