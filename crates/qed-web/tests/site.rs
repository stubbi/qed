//! Integration tests against a real Postgres: every route renders, every page has a title, a
//! canonical URL and a description, unverified records are `noindex`, the OpenAPI document
//! matches the router, MCP answers, and the busiest pages stay within their budgets.
//!
//! They need `DATABASE_URL` pointing at a server where the user may create databases. Each run
//! creates a fresh database, seeds it with the development fixtures and drops it afterwards.
//! Without `DATABASE_URL` the tests print a note and pass.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use qed_web::config::Config;
use qed_web::pisa::FakePisa;
use qed_web::state::AppState;
use sqlx::PgPool;
use tower::ServiceExt;

struct Db {
    admin: String,
    name: String,
    pool: PgPool,
}

async fn fresh_db() -> Option<Db> {
    let admin = std::env::var("DATABASE_URL").ok()?;
    let name = format!("qed_test_{}", uuid::Uuid::new_v4().simple());
    let admin_pool = PgPool::connect(&admin)
        .await
        .expect("connect to DATABASE_URL");
    sqlx::query(&format!("create database {name}"))
        .execute(&admin_pool)
        .await
        .expect("create test database");
    let mut url = url::Url::parse(&admin).expect("DATABASE_URL is a URL");
    url.set_path(&format!("/{name}"));
    let pool = PgPool::connect(url.as_str())
        .await
        .expect("connect to test database");
    Some(Db { admin, name, pool })
}

impl Db {
    async fn drop(self) {
        self.pool.close().await;
        if let Ok(p) = PgPool::connect(&self.admin).await {
            let _ = sqlx::query(&format!(
                "drop database if exists {} with (force)",
                self.name
            ))
            .execute(&p)
            .await;
        }
    }
}

struct App {
    router: Router,
}

struct Resp {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: String,
    bytes: usize,
    millis: u128,
}

impl App {
    async fn req(
        &self,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Resp {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, "qed.so");
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let req = b
            .body(
                body.map(|s| Body::from(s.to_string()))
                    .unwrap_or_else(Body::empty),
            )
            .expect("request");
        let t = Instant::now();
        let resp = self.router.clone().oneshot(req).await.expect("response");
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.expect("body").to_bytes();
        Resp {
            status,
            headers,
            body: String::from_utf8_lossy(&bytes).to_string(),
            bytes: bytes.len(),
            millis: t.elapsed().as_millis(),
        }
    }
    async fn get(&self, uri: &str) -> Resp {
        self.req("GET", uri, &[("accept", "text/html")], None).await
    }
}

async fn app(pool: &PgPool) -> App {
    qed_web::seed::run(
        pool,
        &qed_web::seed::Options {
            l2s_path: None,
            reset: false,
        },
    )
    .await
    .expect("seed");
    sqlx::query("vacuum analyze")
        .execute(pool)
        .await
        .expect("vacuum");
    let names: Vec<(String, String)> =
        sqlx::query_as("select name, '' from theorems where status in ('verified','conditional')")
            .fetch_all(pool)
            .await
            .expect("names");
    let st = Arc::new(AppState::new(
        pool.clone(),
        Config::for_tests("unused"),
        Arc::new(FakePisa::new(names)),
    ));
    st.set_fixtures(true);
    App {
        router: qed_web::app(st),
    }
}

fn attr<'a>(html: &'a str, start: &str) -> Option<&'a str> {
    let i = html.find(start)? + start.len();
    let rest = &html[i..];
    rest.find('"').map(|j| &rest[..j])
}

/// Links on a page to the given prefix, as paths.
fn links(html: &str, prefix: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let needle = format!("href=\"{prefix}");
    let mut rest = html;
    while let Some(i) = rest.find(&needle) {
        let after = &rest[i + 6..];
        if let Some(j) = after.find('"') {
            let path = after[..j]
                .split('#')
                .next()
                .unwrap_or("")
                .replace("&amp;", "&");
            out.insert(path);
        }
        rest = &rest[i + 6..];
    }
    out
}

fn check_head(path: &str, r: &Resp, indexable: bool) {
    assert_eq!(r.status, StatusCode::OK, "{path} answered {}", r.status);
    let html = &r.body;
    let title = html
        .split("<title>")
        .nth(1)
        .and_then(|s| s.split("</title>").next())
        .unwrap_or("");
    assert!(!title.trim().is_empty(), "{path} has no title");
    assert!(
        title.len() <= 120,
        "{path} has a title of {} characters",
        title.len()
    );
    let canonical = attr(html, "<link rel=\"canonical\" href=\"").unwrap_or("");
    assert!(
        canonical.starts_with("https://qed.so/"),
        "{path} has canonical {canonical:?}"
    );
    let desc = attr(html, "<meta name=\"description\" content=\"").unwrap_or("");
    assert!(desc.len() >= 40, "{path} has a short description: {desc:?}");
    let ld = html
        .split("<script type=\"application/ld+json\">")
        .nth(1)
        .and_then(|s| s.split("</script>").next())
        .unwrap_or("");
    let v: serde_json::Value =
        serde_json::from_str(ld).unwrap_or_else(|e| panic!("{path}: JSON-LD does not parse: {e}"));
    assert!(
        v["@graph"]
            .as_array()
            .is_some_and(|g| g.iter().any(|n| n["@type"] == "Organization")),
        "{path}: no Organization in JSON-LD"
    );
    let noindex_meta = html.contains("<meta name=\"robots\" content=\"noindex");
    let noindex_header = r
        .headers
        .get("x-robots-tag")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("noindex"));
    if indexable {
        assert!(
            !noindex_meta && !noindex_header,
            "{path} should be indexable"
        );
    } else {
        assert!(
            noindex_meta && noindex_header,
            "{path} should be noindex in the meta tag and the header"
        );
    }
    assert_eq!(
        html.matches("<h1").count(),
        1,
        "{path} should have exactly one h1"
    );
    assert!(
        !html.contains(" style=\""),
        "{path} has an inline style, which the CSP forbids"
    );
}

#[tokio::test]
async fn the_site_the_api_and_mcp() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;

    // Indexable pages.
    let home = a.get("/").await;
    check_head("/", &home, true);
    let mut indexable: BTreeSet<String> = [
        "/p",
        "/s",
        "/f",
        "/f/mathematics",
        "/f/mathematics/number-theory",
        "/log",
        "/about",
        "/api",
        "/mcp",
        "/submit",
        "/data",
        "/witness",
        "/p/mathlib",
        "/s/mathlib",
        "/s/left-to-solve",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    indexable.extend(links(&home.body, "/t/"));
    let p = a.get("/p/mathlib").await;
    indexable.extend(links(&p.body, "/t/").into_iter().take(15));
    for path in &indexable {
        let r = a.get(path).await;
        check_head(path, &r, true);
    }

    // Pages that must not be indexed.
    let mut hidden: BTreeSet<String> = [
        "/search?q=prime",
        "/status",
        "/log/1",
        "/p/mathlib?after=Nat",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let log = a.get("/log").await;
    hidden.extend(links(&log.body, "/v/"));
    let submissions: Vec<uuid::Uuid> = sqlx::query_scalar("select id from submissions")
        .fetch_all(&db.pool)
        .await
        .expect("submissions");
    hidden.extend(submissions.iter().map(|s| format!("/submit/{s}")));
    let unlisted: Vec<String> = sqlx::query_scalar(
        "select slug from theorems where status not in ('verified','conditional')",
    )
    .fetch_all(&db.pool)
    .await
    .expect("unlisted");
    assert!(
        !unlisted.is_empty(),
        "the fixtures should include unlisted theorems"
    );
    hidden.extend(unlisted.iter().map(|s| qed_web::util::slug_path(s)));
    let builds = links(&p.body, "/p/mathlib/b/");
    hidden.extend(builds);
    for path in &hidden {
        let r = a.get(path).await;
        check_head(path, &r, false);
    }
    // No listed page links to an unlisted theorem.
    for path in &indexable {
        let r = a.get(path).await;
        for u in &unlisted {
            assert!(
                !r.body
                    .contains(&format!("href=\"{}\"", qed_web::util::slug_path(u))),
                "{path} links to unlisted {u}"
            );
        }
    }

    // Errors are pages with noindex and a 404.
    let r = a.get("/t/mathlib/No.such.theorem").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(r.body.contains("noindex"));
    let r = a.get("/no/such/page").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // Markdown forms.
    let r = a
        .req(
            "GET",
            "/t/mathlib/Nat.exists_infinite_primes",
            &[("accept", "text/markdown")],
            None,
        )
        .await;
    assert!(
        r.headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap_or("")
            .starts_with("text/markdown")
    );
    assert!(r.body.starts_with("# Nat.exists_infinite_primes"));
    let r = a.get("/t/mathlib/Nat.exists_infinite_primes.md").await;
    assert!(r.body.contains("```lean"));
    for md in [
        "/index.md",
        "/about.md",
        "/api.md",
        "/mcp.md",
        "/submit.md",
        "/log.md",
        "/s.md",
        "/witness.md",
    ] {
        let r = a.get(md).await;
        assert_eq!(r.status, StatusCode::OK, "{md}");
        assert!(r.body.starts_with("# "), "{md} is not markdown");
    }

    // Sitemaps list only listed theorems, and robots.txt points at them.
    let r = a.get("/robots.txt").await;
    assert!(r.body.contains("Sitemap: https://qed.so/sitemap.xml"));
    let r = a.get("/sitemap.xml").await;
    assert!(r.body.contains("/sitemaps/theorems-1.xml"));
    let r = a.get("/sitemaps/theorems-1.xml").await;
    let listed: i64 = sqlx::query_scalar(
        "select count(*) from theorems where status in ('verified','conditional')",
    )
    .fetch_one(&db.pool)
    .await
    .expect("count");
    assert_eq!(r.body.matches("<loc>").count() as i64, listed);
    for u in &unlisted {
        assert!(
            !r.body.contains(&qed_web::util::slug_path(u)),
            "sitemap lists unlisted {u}"
        );
    }
    for path in [
        "/feed.xml",
        "/p/mathlib/feed.xml",
        "/llms.txt",
        "/sitemaps/pages.xml",
        "/opensearch.xml",
        "/site.webmanifest",
        "/server.json",
        "/data/theorems.jsonl",
        "/data/log.jsonl",
        "/log/key.pem",
        "/favicon.ico",
        "/icon-192.png",
        "/og/site.png",
        "/og/t/mathlib/Nat.exists_infinite_primes.png",
        "/og/p/mathlib.png",
        "/badge/mathlib/Nat.exists_infinite_primes.svg",
        "/0123456789abcdef0123456789abcdef.txt",
        "/healthz",
    ] {
        let r = a.get(path).await;
        assert_eq!(r.status, StatusCode::OK, "{path} answered {}", r.status);
    }
    let r = a.get("/data/theorems.jsonl").await;
    assert_eq!(r.body.lines().count() as i64, listed);
    let r = a.get("/server.json").await;
    let v: serde_json::Value = serde_json::from_str(&r.body).expect("server.json");
    assert_eq!(v["name"], "so.qed/qed");
    assert_eq!(v["remotes"][0]["url"], "https://qed.so/mcp");

    // qed.show redirects permanently to qed.so.
    let req = Request::builder()
        .uri("/t/mathlib/Nat.exists_infinite_primes?x=1")
        .header(header::HOST, "qed.show")
        .body(Body::empty())
        .expect("request");
    let resp = a.router.clone().oneshot(req).await.expect("response");
    assert_eq!(resp.status(), StatusCode::MOVED_PERMANENTLY);
    assert_eq!(
        resp.headers()[header::LOCATION],
        "https://qed.so/t/mathlib/Nat.exists_infinite_primes?x=1"
    );

    // The REST API.
    let r = a.get("/api/v1/theorems?q=prime&limit=2").await;
    let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(v["items"].as_array().map(|a| a.len()), Some(2));
    assert!(v["next_cursor"].is_string());
    assert!(r.headers.contains_key("ratelimit-remaining"));
    let r = a
        .req(
            "GET",
            "/api/v1/theorems",
            &[("origin", "https://example.org")],
            None,
        )
        .await;
    assert_eq!(
        r.headers
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|h| h.to_str().ok()),
        Some("*")
    );
    let r = a
        .get("/api/v1/theorems/mathlib/Nat.exists_infinite_primes")
        .await;
    let t: serde_json::Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(t["status"], "verified");
    assert_eq!(t["kernels"].as_array().map(|k| k.len()), Some(6));
    let vid = t["verification"]["id"]
        .as_str()
        .expect("verification id")
        .to_string();
    let r = a.get(&format!("/api/v1/verifications/{vid}")).await;
    let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
    assert!(v["steps"].as_array().is_some_and(|s| !s.is_empty()));
    let att = v["attestation"].clone();
    let mut stripped = att.clone();
    stripped
        .as_object_mut()
        .expect("object")
        .remove("attestation_sha256");
    assert_eq!(
        qed_web::util::sha256_hex(qed_web::util::canonical_json(&stripped).as_bytes()),
        v["attestation_sha256"].as_str().expect("hash")
    );
    for (path, code) in [
        ("/api/v1/theorems/mathlib/No.such", "not_found"),
        ("/api/v1/verifications/xyz", "bad_request"),
        ("/api/v1/nope", "not_found"),
        ("/api/v1/theorems?limit=500", "bad_request"),
        ("/api/v1/theorems?status=failed", "bad_request"),
    ] {
        let r = a.get(path).await;
        let v: serde_json::Value =
            serde_json::from_str(&r.body).unwrap_or_else(|_| panic!("{path}: not JSON"));
        assert_eq!(v["error"]["code"], code, "{path}");
        assert!(
            v["error"]["message"]
                .as_str()
                .is_some_and(|m| !m.is_empty())
                && v["error"]["next"].as_str().is_some_and(|m| !m.is_empty()),
            "{path}: error without message or next"
        );
    }
    let r = a
        .req(
            "POST",
            "/api/v1/submissions",
            &[("content-type", "application/json")],
            Some(r#"{"kind":"repository","repository":"http://example.org/x","commit":"main"}"#),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(v["error"]["fields"].as_array().map(|f| f.len()), Some(2));
    let body = r#"{"kind":"repository","repository":"https://github.com/example/proofs","commit":"0123456789abcdef0123456789abcdef01234567"}"#;
    let r = a
        .req(
            "POST",
            "/api/v1/submissions",
            &[("content-type", "application/json")],
            Some(body),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
    let sid = v["submission_id"].as_str().expect("id").to_string();
    let again = a
        .req(
            "POST",
            "/api/v1/submissions",
            &[("content-type", "application/json")],
            Some(body),
        )
        .await;
    let v2: serde_json::Value = serde_json::from_str(&again.body).expect("json");
    assert_eq!(v2["already_submitted"], true);
    let r = a.get(&format!("/submit/{sid}")).await;
    check_head("/submit/{id}", &r, false);
    let r = a
        .req(
            "POST",
            "/api/v1/check",
            &[("content-type", "application/json")],
            Some(r#"{"code":"theorem t : 1 = 1 := by sorry"}"#),
        )
        .await;
    let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(v["ok"], false);

    // The OpenAPI document and the router agree.
    let doc: serde_json::Value =
        serde_json::from_str(&a.get("/api/openapi.json").await.body).expect("openapi");
    let documented: BTreeSet<String> = doc["paths"]
        .as_object()
        .expect("paths")
        .keys()
        .cloned()
        .collect();
    let listed_paths: BTreeSet<String> = qed_web::openapi::PATHS
        .iter()
        .map(|(_, p)| p.to_string())
        .collect();
    assert_eq!(
        documented, listed_paths,
        "openapi::PATHS and the document differ"
    );
    let source = include_str!("../src/lib.rs");
    let block = source
        .split("let api = Router::new()")
        .nth(1)
        .and_then(|s| s.split(".fallback(").next())
        .expect("api router block");
    let routed: BTreeSet<String> = block
        .split(".route(")
        .skip(1)
        .filter_map(|s| s.trim_start().strip_prefix('"')?.split('"').next())
        .map(|p| format!("/api/v1{}", p.replace("{*name}", "{name}")))
        .collect();
    assert_eq!(
        routed, documented,
        "the API router and the OpenAPI document differ"
    );
    for (method, path) in qed_web::openapi::PATHS {
        let concrete = path
            .replace("{project}", "mathlib")
            .replace("{name}", "Nat.exists_infinite_primes")
            .replace("{id}", &vid)
            .replace("{n}", "1")
            .replace("{seq}", "1")
            .replace("{slug}", "mathlib");
        let r = a
            .req(
                &method.to_uppercase(),
                &concrete,
                &[("content-type", "application/json")],
                if *method == "post" { Some("{}") } else { None },
            )
            .await;
        assert!(
            !r.body.contains("There is no such endpoint"),
            "{method} {path} is documented but not routed"
        );
    }

    // MCP: initialize, list tools with annotations, call a tool, read a resource.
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
    assert!(r.body.contains("\"name\":\"qed\""));
    let r = mcp(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).await;
    let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
    let tools = v["result"]["tools"].as_array().expect("tools");
    let names: BTreeSet<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    for n in [
        "search_theorems",
        "get_theorem",
        "get_verification",
        "get_log_head",
        "list_sources",
        "submit_repository",
        "submit_pair",
        "check_lean",
    ] {
        assert!(names.contains(n), "tool {n} missing");
    }
    for t in tools {
        assert!(t["title"].is_string(), "tool without a title");
        assert!(
            t["annotations"]["readOnlyHint"].is_boolean()
                && t["annotations"]["destructiveHint"] == false,
            "tool {} lacks hints",
            t["name"]
        );
    }
    let r = mcp(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_theorem","arguments":{"project":"mathlib","name":"Nat.exists_infinite_primes"}}}"#).await;
    let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(v["result"]["structuredContent"]["status"], "verified");
    let r = mcp(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"get_theorem","arguments":{"project":"mathlib","name":"No.such"}}}"#).await;
    let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(v["result"]["isError"], true);
    assert_eq!(
        v["result"]["structuredContent"]["error"]["code"],
        "not_found"
    );
    let r = mcp(r#"{"jsonrpc":"2.0","id":5,"method":"resources/read","params":{"uri":"https://qed.so/t/mathlib/Nat.exists_infinite_primes"}}"#).await;
    assert!(
        r.body.contains("# Nat.exists_infinite_primes"),
        "{}",
        r.body
    );
    let r = a.get("/mcp").await;
    check_head("/mcp", &r, true);

    // Budgets: the theorem page under 50 kB compressed and fast, its query on an index.
    let r = a
        .req(
            "GET",
            "/t/mathlib/Nat.exists_infinite_primes",
            &[("accept-encoding", "br")],
            None,
        )
        .await;
    assert!(
        r.bytes < 50_000,
        "theorem page is {} bytes compressed",
        r.bytes
    );
    let r = a.get("/t/mathlib/Nat.exists_infinite_primes").await;
    assert!(r.millis < 1500, "theorem page took {} ms", r.millis);
    for path in ["/", "/p/mathlib", "/search?q=prime", "/log"] {
        let r = a.req("GET", path, &[("accept-encoding", "br")], None).await;
        assert!(r.bytes < 50_000, "{path} is {} bytes compressed", r.bytes);
    }
    let plan: serde_json::Value = sqlx::query_scalar("explain (format json) select * from theorems where slug = 'mathlib/Nat.exists_infinite_primes'")
        .fetch_one(&db.pool)
        .await
        .expect("plan");
    assert!(
        plan.to_string().contains("Index"),
        "theorem lookup does not use an index: {plan}"
    );

    db.drop().await;
}
