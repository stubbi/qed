//! The canonical domain changes without breaking existing API or MCP clients.
mod common;

use std::sync::Arc;

use axum::http::{StatusCode, header};
use common::App;
use qed_web::{config::Config, state::AppState};

fn site_with(change: impl FnOnce(&mut Config)) -> App {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://nobody@127.0.0.1:9/none")
        .expect("a lazy pool");
    let mut config = Config::for_tests("unused");
    change(&mut config);
    App {
        router: qed_web::app(Arc::new(AppState::new(
            pool,
            config,
            qed_web::pisa::from_config(None),
        ))),
    }
}

fn site(include_canonical_alias: bool) -> App {
    site_with(|config| {
        if include_canonical_alias {
            config.redirect_hosts.push("qedsquare.com".into());
        }
    })
}

#[tokio::test]
async fn staging_never_redirects_the_future_canonical_host_back_to_qed_so() {
    let site = site_with(|config| {
        config.origin = "https://qed.so".into();
        config.host = "qed.so".into();
    });
    let response = site
        .req("GET", "/api/v1/version", &[("host", "qedsquare.com")], None)
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert!(!response.headers.contains_key(header::LOCATION));
}

#[tokio::test]
async fn aliases_redirect_once_with_the_original_path_and_query() {
    let site = site(false);
    for host in [
        "qed.so",
        "www.qed.so",
        "qed.show",
        "www.qed.show",
        "www.qedsquare.com",
        "qedsquared.com",
        "www.qedsquared.com",
        "qedsquare.org",
        "www.qedsquare.org",
        "qedsquared.org",
        "www.qedsquared.org",
        "qed2.org",
        "www.qed2.org",
        "QEDSQUARED.COM:443",
    ] {
        let response = site
            .req(
                "POST",
                "/t/a/Name.%C3%A9?x=a%2Fb&x=2",
                &[("host", host)],
                Some("proof"),
            )
            .await;
        assert_eq!(
            response.status,
            StatusCode::PERMANENT_REDIRECT,
            "{host}: {}",
            response.body
        );
        assert_eq!(
            response.headers[header::LOCATION],
            "https://qedsquare.com/t/a/Name.%C3%A9?x=a%2Fb&x=2",
            "{host}"
        );
    }
}

#[tokio::test]
async fn the_canonical_host_never_redirects_even_when_listed_as_an_alias() {
    let site = site(true);
    for host in ["qedsquare.com", "QEDSQUARE.COM:443"] {
        let response = site
            .req("GET", "/api/v1/version", &[("host", host)], None)
            .await;
        assert_eq!(response.status, StatusCode::OK, "{host}: {}", response.body);
        assert!(!response.headers.contains_key(header::LOCATION));
    }
    let response = site
        .req(
            "GET",
            "/api/v1/version",
            &[("host", "unrelated.example")],
            None,
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert!(!response.headers.contains_key(header::LOCATION));
}

#[tokio::test]
async fn legacy_api_posts_and_mcp_initialization_are_served_directly() {
    let site = site(false);
    let response = site
        .req(
            "POST",
            "/api/v1/check",
            &[("host", "qed.so"), ("content-type", "application/json")],
            Some(r#"{"code":"theorem sample : True := trivial"}"#),
        )
        .await;
    assert_eq!(
        response.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        response.body
    );
    assert!(response.body.contains("not_available"), "{}", response.body);
    assert!(!response.headers.contains_key(header::LOCATION));
    let response = site.req("POST", "/mcp", &[
        ("host", "qed.so"), ("content-type", "application/json"),
        ("accept", "application/json, text/event-stream"),
    ], Some(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"legacy","version":"1"}}}"#)).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.body);
    assert!(response.body.contains("serverInfo"), "{}", response.body);
    assert!(!response.headers.contains_key(header::LOCATION));
    let response = site.req("POST", "/mcp", &[
        ("host", "unrelated.example"), ("content-type", "application/json"),
        ("accept", "application/json, text/event-stream"),
    ], Some(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"foreign","version":"1"}}}"#)).await;
    assert_eq!(response.status, StatusCode::FORBIDDEN, "{}", response.body);
}

#[tokio::test]
async fn legacy_mcp_resource_uris_still_resolve_after_the_move() {
    let Some(db) = common::fresh_db().await else {
        return;
    };
    let site = common::app(&db.pool).await;
    let response = site.req("POST", "/mcp", &[
        ("host", "qed.so"), ("content-type", "application/json"),
        ("accept", "application/json, text/event-stream"),
        ("mcp-protocol-version", "2025-06-18"),
    ], Some(r#"{"jsonrpc":"2.0","id":2,"method":"resources/read","params":{"uri":"https://qed.so/t/mathlib/Nat.exists_infinite_primes"}}"#)).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.body);
    let value: serde_json::Value = serde_json::from_str(&response.body).expect("MCP JSON");
    assert!(
        value["result"]["contents"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("Nat.exists_infinite_primes")),
        "{value}"
    );
    db.drop().await;
}
