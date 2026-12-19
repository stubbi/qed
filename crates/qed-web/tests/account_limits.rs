//! Limits per account on the site (migrations/0457_account_limits.sql): a request with a credential
//! counts against its account at the account's own limit, the rate-limit headers say that limit,
//! `GET /api/v1/account/limits` shows it, and the limits counted from rows hold across two server
//! processes.

mod common;

use axum::http::StatusCode;
use common::*;
use qed_core::db::account_limits::{self as limits, Change, Limit, Target};
use qed_core::db::{native, verification_batches as batches};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

async fn account(pool: &PgPool, handle: &str) -> Uuid {
    sqlx::query_scalar("select id from identities where handle = $1")
        .bind(format!("qed:{handle}"))
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Set limits on an account before the site reads them, so that no cached read hides them.
async fn raise(pool: &PgPool, id: Uuid, values: &[(Limit, i64)]) {
    limits::set(
        pool,
        &Target::Account { id, handle: None },
        &Change {
            values: values.to_vec(),
            ..Change::default()
        },
        "test",
    )
    .await
    .unwrap();
}

async fn token_for(pool: &PgPool, handle: &str, c: char) -> String {
    let token = format!("qed_{}", c.to_string().repeat(64));
    native::issue_token(pool, handle, &qed_core::sha256_hex(token.as_bytes()))
        .await
        .unwrap();
    token
}

fn json(r: &Resp) -> Value {
    serde_json::from_str(&r.body).unwrap_or_else(|e| panic!("{e}: {}", r.body))
}

fn header<'a>(r: &'a Resp, name: &str) -> &'a str {
    r.headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
}

/// An account's requests count against its own limit, whatever the address, and the answer says
/// which limit and where to read it.
#[tokio::test]
async fn an_accounts_requests_count_against_its_own_limit() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = app(&db.pool).await;
    let token = token_for(&db.pool, "alice", 'a').await;
    let alice = account(&db.pool, "alice").await;
    raise(&db.pool, alice, &[(Limit::ApiRequestsPerMinute, 5)]).await;
    let auth = format!("Bearer {token}");
    let with_token = [("authorization", auth.as_str())];

    let r = site
        .req("GET", "/api/v1/account/limits", &with_token, None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(header(&r, "ratelimit-limit"), "5");
    assert_eq!(header(&r, "cache-control"), "private, no-store");
    let v = json(&r);
    assert_eq!(v["account"], alice.to_string());
    assert_eq!(v["plan"], "default");
    assert_eq!(v["batch_access"], false);
    let api = &v["limits"]["api_requests_per_minute"];
    assert_eq!(
        (api["limit"].as_i64(), api["from"].as_str()),
        (Some(5), Some("account"))
    );
    // This request counted, unless a minute began between its count and its answer.
    assert!(matches!(api["used"].as_i64(), Some(0 | 1)), "{api}");
    let drafts = &v["limits"]["drafts_per_hour"];
    assert_eq!(drafts, &json!({"limit": 20, "from": "plan", "used": 0}));
    assert_eq!(v["limits"]["mcp_requests_per_minute"]["limit"], 300);
    assert_eq!(v["limits"]["export_checks_in_flight"]["limit"], 4);
    assert_eq!(
        v["limits"]["kernel_seconds_past_30s_per_month"],
        json!({"limit": 0, "from": "plan", "used": null})
    );
    assert_eq!(v["limits"]["upload_bytes_per_day"]["limit"], 1_i64 << 30);
    assert_eq!(v["limits"]["batch_items_per_hour"]["used"], 0);

    // Twelve requests in all: whichever minute they fall in, one minute holds six.
    let mut refused = None;
    for _ in 0..11 {
        let r = site.req("GET", "/api/v1/fields", &with_token, None).await;
        if r.status == StatusCode::TOO_MANY_REQUESTS {
            refused = Some(r);
            break;
        }
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        assert_eq!(header(&r, "ratelimit-limit"), "5");
    }
    let refused = refused.expect("a sixth request in a minute is refused");
    assert_eq!(header(&refused, "ratelimit-limit"), "5");
    assert_eq!(header(&refused, "ratelimit-remaining"), "0");
    assert!(!header(&refused, "retry-after").is_empty());
    let e = json(&refused);
    assert_eq!(e["error"]["code"], "rate_limited");
    assert!(
        e["error"]["message"]
            .as_str()
            .unwrap()
            .contains("This account has used its 5 API requests a minute"),
        "{e}"
    );
    assert!(
        e["error"]["next"]
            .as_str()
            .unwrap()
            .contains("/api/v1/account/limits"),
        "{e}"
    );
    // A read without a credential from the same address counts against the address.
    let anonymous = site.req("GET", "/api/v1/fields", &[], None).await;
    assert_eq!(anonymous.status, StatusCode::OK);
    assert_eq!(header(&anonymous, "ratelimit-limit"), "600");

    // No credential, or one that belongs to no account: 401.
    let none = site.req("GET", "/api/v1/account/limits", &[], None).await;
    assert_eq!(none.status, StatusCode::UNAUTHORIZED);
    for wrong in [
        format!("Bearer qed_{}", "f".repeat(64)),
        format!("Bearer qedv_{}", "f".repeat(64)),
    ] {
        let r = site
            .req(
                "GET",
                "/api/v1/account/limits",
                &[("authorization", wrong.as_str())],
                None,
            )
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{wrong}: {}", r.body);
    }
    db.drop().await;
}

/// MCP requests with a token count against the account's MCP limit.
#[tokio::test]
async fn mcp_requests_with_a_token_count_against_the_account() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = app(&db.pool).await;
    let token = token_for(&db.pool, "bob", 'b').await;
    let bob = account(&db.pool, "bob").await;
    raise(&db.pool, bob, &[(Limit::McpRequestsPerMinute, 4)]).await;
    let auth = format!("Bearer {token}");
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                      "params": {"name": "list_fields", "arguments": {}}})
    .to_string();
    let headers = [
        ("content-type", "application/json"),
        ("accept", "application/json, text/event-stream"),
        ("authorization", auth.as_str()),
    ];
    // A tool call counts twice, as the request and as the call: ten calls hold a minute of five.
    let mut refused = None;
    for _ in 0..10 {
        let r = site.req("POST", "/mcp", &headers, Some(&body)).await;
        let limited =
            r.status == StatusCode::TOO_MANY_REQUESTS || r.body.contains("\"rate_limited\"");
        if limited {
            refused = Some(r);
            break;
        }
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }
    let refused = refused.expect("a fifth MCP request in a minute is refused");
    assert!(
        refused
            .body
            .contains("This account has used its 4 MCP requests a minute"),
        "{}",
        refused.body
    );
    db.drop().await;
}

/// Two server processes, each with its own in-memory windows, on one database: new drafts and
/// batch items are counted from their rows, so the limit holds across both.
#[tokio::test]
async fn row_counted_limits_hold_across_two_processes() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = &db.pool;
    let a = app(pool).await;
    let b = app_seeded(pool, |_| {}).await;

    // Drafts: two through one process and one through the other, at a limit of two an hour.
    let token = token_for(pool, "carol", 'c').await;
    let carol = account(pool, "carol").await;
    raise(pool, carol, &[(Limit::DraftsPerHour, 2)]).await;
    let auth = format!("Bearer {token}");
    let headers = [
        ("authorization", auth.as_str()),
        ("content-type", "application/json"),
    ];
    let push = |n: usize| {
        let revision = qed_source::Revision::new(
            TOOLCHAIN.into(),
            format!("theorem t{n} : True := trivial"),
            None,
        )
        .unwrap();
        serde_json::to_string(&revision).unwrap()
    };
    let path = "/api/v1/native/projects/limits/drafts";
    for (n, site) in [(0, &a), (1, &b)] {
        let r = site.req("POST", path, &headers, Some(&push(n))).await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    }
    // Process a has counted one upload in memory, under the limit; the rows hold two.
    let r = a.req("POST", path, &headers, Some(&push(2))).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.body);
    assert_eq!(header(&r, "ratelimit-limit"), "2");
    assert!(!header(&r, "retry-after").is_empty());
    assert!(
        r.body
            .contains("This account has used its 2 new drafts an hour"),
        "{}",
        r.body
    );
    let shown = json(
        &b.req(
            "GET",
            "/api/v1/account/limits",
            &[("authorization", auth.as_str())],
            None,
        )
        .await,
    );
    assert_eq!(
        shown["limits"]["drafts_per_hour"],
        json!({"limit": 2, "from": "account", "used": 2})
    );

    // Batch items: a granted account at one item an hour sends one through each process.
    const ENV: &str = "v4.36.0-limits";
    sqlx::query("insert into environments (id, toolchain) values ($1, 'leanprover/lean4:v4.36.0')")
        .bind(ENV)
        .execute(pool)
        .await
        .unwrap();
    let bench: Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('agent', 'qed:bench', 'Bench')
         returning id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let credential = format!("qedv_{}", "e".repeat(64));
    batches::issue(
        pool,
        batches::Grant {
            owner: bench,
            environments: &[ENV.into()],
            items_per_hour: None,
            in_flight: None,
            bytes_per_hour: None,
            by: "test",
        },
        &qed_core::sha256_hex(credential.as_bytes()),
    )
    .await
    .unwrap();
    raise(pool, bench, &[(Limit::BatchItemsPerHour, 1)]).await;
    let batch = |key: &str| {
        json!({"schema": "qed.verification-batch/v1", "request_id": Uuid::new_v4(), "items": [{
            "key": key, "environment": ENV,
            "input": {"kind": "pair",
                "challenge": [{"module": "Stmt", "path": "Stmt.lean", "text": "theorem main : True := sorry"}],
                "solution": {"path": "Proof.lean", "text": "import Stmt\ntheorem solution : True := True.intro"},
                "comparison": {"kind": "statement", "module": "Stmt", "target": "main", "result": "solution", "polarity": "proof"}}}]})
        .to_string()
    };
    let bearer = format!("Bearer {credential}");
    let headers = [
        ("authorization", bearer.as_str()),
        ("content-type", "application/json"),
    ];
    let first = a
        .req(
            "POST",
            "/api/v1/verification-batches",
            &headers,
            Some(&batch("one")),
        )
        .await;
    assert_eq!(first.status, StatusCode::ACCEPTED, "{}", first.body);
    let second = b
        .req(
            "POST",
            "/api/v1/verification-batches",
            &headers,
            Some(&batch("two")),
        )
        .await;
    assert_eq!(
        second.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        second.body
    );
    assert!(
        second.body.contains("verification_quota"),
        "{}",
        second.body
    );
    let shown = json(
        &a.req(
            "GET",
            "/api/v1/account/limits",
            &[("authorization", bearer.as_str())],
            None,
        )
        .await,
    );
    assert_eq!(shown["batch_access"], true);
    assert_eq!(
        shown["limits"]["batch_items_per_hour"],
        json!({"limit": 1, "from": "account", "used": 1})
    );
    assert_eq!(
        shown["limits"]["batch_items_in_flight"],
        json!({"limit": 10, "from": "plan", "used": 1})
    );
    db.drop().await;
}
