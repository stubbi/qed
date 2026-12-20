//! A handler must never authenticate a credential that escaped account rate limiting.
mod common;

use std::sync::Arc;

use axum::http::StatusCode;
use common::{App, Resp, app, app_seeded, fresh_db, seed};
use qed_core::db::account_limits::{self as limits, Change, Limit, Target};
use qed_core::db::verification_batches as batches;
use qed_web::{config::Config, ratelimit::READ, state::AppState};
use serde_json::json;
use uuid::Uuid;

const POST: &str = "/api/v1/verification-batches";

fn exhaust_auth(st: &AppState) {
    // An in-process request has no peer. Only its authentication window is full.
    for _ in 0..READ.limit {
        st.limiter.hit(READ, "native-auth:unknown");
    }
}

async fn batch(site: &App, auth: &str, body: &str) -> Resp {
    site.req(
        "POST",
        POST,
        &[
            ("authorization", auth),
            ("content-type", "application/json"),
        ],
        Some(body),
    )
    .await
}

#[tokio::test]
async fn failed_credential_lookups_stop_rest_and_mcp_before_dispatch() {
    // An already closed pool makes lookup fail deterministically, without a database.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://nobody@127.0.0.1:9/none")
        .unwrap();
    pool.close().await;
    let st = Arc::new(AppState::new(pool, Config::for_tests("unused")));
    let site = App {
        router: qed_web::app(st.clone()),
    };
    let path = "/api/v1/no-such-operation";
    assert_eq!(site.get(path).await.status, StatusCode::NOT_FOUND);
    for prefix in ["qed_", "qedv_"] {
        let auth = format!("Bearer {prefix}{}", "a".repeat(64));
        for (method, uri) in [("GET", path), ("POST", "/mcp")] {
            let r = site
                .req(method, uri, &[("authorization", &auth)], None)
                .await;
            assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.body);
            assert_eq!(r.headers["retry-after"], "60");
            assert!(r.body.contains("unavailable"), "{}", r.body);
            assert!(!r.body.contains(&auth));
        }
    }

    // A failed lookup is not cached as an invalid token. At the address limit the same
    // request gets the authentication error without a second trip to the closed pool.
    let auth = format!("Bearer qedv_{}", "a".repeat(64));
    let mut r = None;
    for _ in 0..3 {
        exhaust_auth(&st);
        let got = batch(&site, &auth, "{}").await;
        // A minute may have begun just after we filled the window.
        if got.status != StatusCode::SERVICE_UNAVAILABLE {
            r = Some(got);
            break;
        }
    }
    let r = r.expect("the address's authentication window should be full");
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.body);
    assert!(
        r.body.contains("authentication requests a minute"),
        "{}",
        r.body
    );
    assert!(r.headers.contains_key("retry-after"));
    assert_eq!(site.get(path).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn no_batch_runs_outside_a_zero_account_limit() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let env = "v4.36.0-limits";
    sqlx::query("insert into environments (id, toolchain) values ($1, 'leanprover/lean4:v4.36.0')")
        .bind(env)
        .execute(&db.pool)
        .await
        .unwrap();
    let owner: Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('agent', 'qed:bench', 'Bench') returning id"
    ).fetch_one(&db.pool).await.unwrap();
    let credential = format!("qedv_{}", "b".repeat(64));
    let auth = format!("Bearer {credential}");
    let body = json!({"schema": "qed.verification-batch/v1", "request_id": Uuid::new_v4(), "items": [{
        "key": "one", "environment": env,
        "input": {"kind": "pair",
            "challenge": [{"module": "Stmt", "path": "Stmt.lean", "text": "theorem main : True := sorry"}],
            "solution": {"path": "Proof.lean", "text": "import Stmt\ntheorem solution : True := True.intro"},
            "comparison": {"kind": "statement", "module": "Stmt", "target": "main", "result": "solution", "polarity": "proof"}}}]})
        .to_string();
    let unissued = app_seeded(&db.pool, |_| {}).await;
    assert_eq!(
        batch(&unissued, &auth, &body).await.status,
        StatusCode::UNAUTHORIZED
    );

    batches::issue(
        &db.pool,
        batches::Grant {
            owner,
            environments: &[env.to_string()],
            items_per_hour: None,
            in_flight: None,
            bytes_per_hour: None,
            by: "test",
        },
        &qed_core::sha256_hex(credential.as_bytes()),
    )
    .await
    .unwrap();
    limits::set(
        &db.pool,
        &Target::Account {
            id: owner,
            handle: None,
        },
        &Change {
            values: vec![(Limit::ApiRequestsPerMinute, 0)],
            ..Change::default()
        },
        "test",
    )
    .await
    .unwrap();

    // A new grant must not let the private handler upgrade a cached refusal to a success.
    let previously_refused = batch(&unissued, &auth, &body).await;
    assert!(
        matches!(
            previously_refused.status,
            StatusCode::UNAUTHORIZED | StatusCode::TOO_MANY_REQUESTS
        ),
        "{}",
        previously_refused.body
    );
    let limited = app_seeded(&db.pool, |st| exhaust_auth(st)).await;
    let r = batch(&limited, &auth, &body).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.body);
    assert!(r.headers.contains_key("retry-after"));
    let normal = app_seeded(&db.pool, |_| {}).await;
    let r = batch(&normal, &auth, &body).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.body);
    assert_eq!(r.headers["ratelimit-limit"], "0");
    let made: i64 =
        sqlx::query_scalar("select count(*) from verification_batches where owner_id = $1")
            .bind(owner)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(made, 0);
    db.drop().await;
}

#[tokio::test]
async fn public_fields_with_account_limits_are_not_shared() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = app(&db.pool).await;
    let token = format!("qed_{}", "d".repeat(64));
    qed_core::db::native::issue_token(&db.pool, "dana", &qed_core::sha256_hex(token.as_bytes()))
        .await
        .unwrap();
    let auth = format!("Bearer {token}");
    let path = "/api/v1/fields";
    let personal = site
        .req("GET", path, &[("authorization", &auth)], None)
        .await;
    assert_eq!(personal.status, StatusCode::OK, "{}", personal.body);
    assert!(personal.headers.contains_key("ratelimit-remaining"));
    assert_eq!(personal.headers["cache-control"], "private, no-store");
    let anonymous = site.get(path).await;
    assert_eq!(anonymous.status, StatusCode::OK, "{}", anonymous.body);
    assert_eq!(anonymous.headers["cache-control"], "public, max-age=30");
    assert_eq!(personal.body, anonymous.body);
    db.drop().await;
}
