//! Integration tests against a real Postgres: every route renders, every page has a title, a
//! canonical URL and a description, unverified records are `noindex`, the OpenAPI document
//! matches the router, MCP answers, and the busiest pages stay within their budgets.
//!
//! They need `DATABASE_URL` pointing at a server where the user may create databases. Each run
//! creates a fresh database, seeds it with the development fixtures and drops it afterwards.
//! Without `DATABASE_URL` the tests print a note and pass.

mod common;

use std::collections::BTreeSet;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::*;
use tower::ServiceExt;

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
    let mut indexable: BTreeSet<String> =
        ["/explore", "/about", "/press", "/connect", "/toolchains"]
            .iter()
            .map(|s| s.to_string())
            .collect();
    // Theorems are linked at their projects' addresses, never at the old `/t/` ones.
    let explore = a.get("/explore").await;
    for body in [&home.body, &explore.body] {
        assert!(links(body, "/t/").is_empty(), "{}", body);
    }
    let mut theorems = BTreeSet::new();
    for prefix in [
        "/leanprover-community/mathlib4/",
        "/lefttosolve2/open-math-agents/",
        "/p/qed-dev-examples/",
    ] {
        theorems.extend(links(&home.body, prefix));
        theorems.extend(links(&explore.body, prefix).into_iter().take(5));
    }
    assert!(theorems.len() > 1, "{theorems:?}");
    indexable.extend(theorems.iter().cloned());
    // AGENTS.md, "Search and agents": titles and descriptions differ on every indexable page, and
    // every entry and the pages agents read first link their Markdown copy.
    let mut titles = std::collections::BTreeMap::new();
    let mut descriptions = std::collections::BTreeMap::new();
    for path in &indexable {
        let r = a.get(path).await;
        check_head(path, &r, true);
        let title = r
            .body
            .split("<title>")
            .nth(1)
            .and_then(|s| s.split("</title>").next());
        if let Some(other) = titles.insert(title.unwrap_or("").to_string(), path.clone()) {
            panic!("{path} and {other} share the title {title:?}");
        }
        let desc = attr(&r.body, "<meta name=\"description\" content=\"").unwrap_or("");
        if let Some(other) = descriptions.insert(desc.to_string(), path.clone()) {
            panic!("{path} and {other} share the description {desc:?}");
        }
        if theorems.contains(path) || path == "/connect" {
            assert!(
                r.body
                    .contains("<link rel=\"alternate\" type=\"text/markdown\""),
                "{path} has no Markdown copy linked"
            );
        }
    }

    // Pages that must not be indexed.
    let mut hidden: BTreeSet<String> = [
        "/explore?q=prime",
        "/explore?field=mathematics&sort=used",
        "/search?mode=statement&statement=theorem+t+%3A+1+%3D+1",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let runs: Vec<uuid::Uuid> = sqlx::query_scalar("select id from verifications limit 5")
        .fetch_all(&db.pool)
        .await
        .expect("verifications");
    hidden.extend(runs.iter().map(|v| format!("/runs/{v}")));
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
    let mut unlisted_pages = Vec::new();
    for slug in &unlisted {
        unlisted_pages.push(theorem_page(&db.pool, slug).await);
    }
    hidden.extend(unlisted_pages.iter().cloned());
    for path in &hidden {
        let r = a.get(path).await;
        check_head(path, &r, false);
    }
    // No listed page links to an unlisted theorem.
    for path in &indexable {
        let r = a.get(path).await;
        for u in &unlisted_pages {
            assert!(
                !r.body.contains(&format!("href=\"{u}\"")),
                "{path} links to unlisted {u}"
            );
        }
    }

    // Errors are pages with noindex and a 404.
    for path in [
        "/t/mathlib/No.such.theorem",
        "/leanprover-community/mathlib4/No.such.theorem",
    ] {
        let r = a.get(path).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{path}");
        assert!(r.body.contains("noindex"), "{path}");
    }
    let r = a.get("/no/such/page").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // Retired pages are gone, or moved for good where something replaces them.
    for path in [
        "/p",
        "/p/mathlib",
        "/s",
        "/s/mathlib",
        "/log",
        "/log/1",
        "/submit",
        "/status",
    ] {
        assert_eq!(a.get(path).await.status, StatusCode::NOT_FOUND, "{path}");
    }
    for (from, to) in [
        ("/f", "/explore"),
        (
            "/f/mathematics/number-theory",
            "/explore?field=mathematics%2Fnumber-theory",
        ),
        ("/api", "/connect#api"),
        ("/cli", "/connect#cli"),
        ("/data", "/connect#data"),
        ("/witness", "/connect#witness"),
        ("/search?q=prime", "/explore?q=prime"),
        ("/search", "/explore"),
    ] {
        let r = a.get(from).await;
        assert_eq!(r.status, StatusCode::PERMANENT_REDIRECT, "{from}");
        assert_eq!(r.headers[header::LOCATION], to, "{from}");
    }
    let r = a.req("GET", "/mcp", &[("accept", "text/html")], None).await;
    assert_eq!(r.headers[header::LOCATION], "/connect#mcp");
    // Markdown forms.
    let r = a
        .req(
            "GET",
            "/leanprover-community/mathlib4/Nat.exists_infinite_primes",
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
    let r = a
        .get("/leanprover-community/mathlib4/Nat.exists_infinite_primes.md")
        .await;
    assert!(r.body.contains("```lean"));
    for md in ["/index.md", "/about.md", "/connect.md"] {
        let r = a.get(md).await;
        assert_eq!(r.status, StatusCode::OK, "{md}");
        assert!(r.body.starts_with("# "), "{md} is not markdown");
    }

    // llms.txt names every section an agent may need (AGENTS.md, Search and agents), and each
    // link answers.
    let llms = a.get("/llms.txt").await.body;
    for section in ["/explore?q=prime", "/connect.md", "/about.md", "/press"] {
        assert!(
            llms.contains(&format!("https://qedsquare.com{section}")),
            "llms.txt lacks {section}"
        );
        assert_eq!(a.get(section).await.status, StatusCode::OK, "{section}");
    }

    // Sitemaps list only listed theorems, and robots.txt points at them.
    let r = a.get("/robots.txt").await;
    assert!(
        r.body
            .contains("Sitemap: https://qedsquare.com/sitemap.xml")
    );
    // security.txt (RFC 9116) names the private channel of SECURITY.md and has not expired.
    let r = a.get("/.well-known/security.txt").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        r.headers[axum::http::header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
    assert!(
        r.body
            .contains("Contact: https://github.com/stubbi/qed/security/advisories/new\n")
    );
    assert!(
        r.body
            .contains("Canonical: https://qedsquare.com/.well-known/security.txt\n")
    );
    let expires = r
        .body
        .lines()
        .find_map(|l| l.strip_prefix("Expires: "))
        .and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok())
        .expect("an RFC 3339 Expires field");
    let left = expires.with_timezone(&chrono::Utc) - chrono::Utc::now();
    assert!(left > chrono::Duration::days(30) && left < chrono::Duration::days(365));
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
    for u in &unlisted_pages {
        assert!(
            !r.body.contains(&format!("https://qedsquare.com{u}</loc>")),
            "sitemap lists unlisted {u}"
        );
    }
    for path in [
        "/feed.xml",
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
        "/badge/mathlib/Nat.exists_infinite_primes.svg",
        "/0123456789abcdef0123456789abcdef.txt",
        "/healthz",
    ] {
        let r = a.get(path).await;
        assert_eq!(r.status, StatusCode::OK, "{path} answered {}", r.status);
    }
    // The course's old addresses are no pages of QED: plain 404s that frame nothing, in no
    // sitemap and not in llms.txt.
    for path in [
        "/learn",
        "/learn/lean-4-from-scratch",
        "/learn/1.2",
        "/learn/lean-4-from-scratch/1.2",
        "/learn/lean-4-from-scratch/1.2/1",
        "/learn/lean-4-from-scratch/certificate",
        "/certificates/C7K3M9P2",
    ] {
        let r = a.get(path).await;
        assert_eq!(
            r.status,
            StatusCode::NOT_FOUND,
            "{path} answered {}",
            r.status
        );
        let policy = r.headers["content-security-policy"].to_str().unwrap_or("");
        assert!(!policy.contains("frame-src"), "{path} allows frames");
    }
    assert!(!a.get("/sitemaps/pages.xml").await.body.contains("/learn"));
    assert!(!llms.contains("/learn"), "llms.txt names /learn");
    // One browser colour (design.md, Colour tokens): the manifest's, every page's theme-color
    // and the stylesheet's page colour agree, so the chrome does not change between pages.
    let r = a.get("/site.webmanifest").await;
    let m: serde_json::Value = serde_json::from_str(&r.body).expect("manifest");
    assert_eq!(m["theme_color"], qed_web::seo::THEME_COLOR);
    assert_eq!(m["background_color"], qed_web::seo::THEME_COLOR);
    let css = include_str!("../../../web/static/site.css");
    assert!(css.contains(&format!("--qa-paper:{}", qed_web::seo::THEME_COLOR)));
    for path in ["/", "/explore", "/about", "/auth", "/connect", "/nope"] {
        let r = a.get(path).await;
        assert!(
            r.body.contains(&format!(
                "<meta name=\"theme-color\" content=\"{}\">",
                qed_web::seo::THEME_COLOR
            )),
            "{path} has another theme-color"
        );
    }
    let r = a.get("/data/theorems.jsonl").await;
    assert_eq!(r.body.lines().count() as i64, listed);
    let r = a.get("/server.json").await;
    let v: serde_json::Value = serde_json::from_str(&r.body).expect("server.json");
    assert_eq!(v["name"], "com.qedsquare/qed");
    assert_eq!(v["repository"]["url"], "https://github.com/stubbi/qed");
    assert_eq!(v["remotes"][0]["url"], "https://qedsquare.com/mcp");

    // qed.show redirects permanently to qedsquare.com.
    let req = Request::builder()
        .uri("/t/mathlib/Nat.exists_infinite_primes?x=1")
        .header(header::HOST, "qed.show")
        .body(Body::empty())
        .expect("request");
    let resp = a.router.clone().oneshot(req).await.expect("response");
    assert_eq!(resp.status(), StatusCode::PERMANENT_REDIRECT);
    assert_eq!(
        resp.headers()[header::LOCATION],
        "https://qedsquare.com/t/mathlib/Nat.exists_infinite_primes?x=1"
    );

    // The REST API.
    let r = a.get("/api/v1/theorems?q=prime&limit=2").await;
    let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(v["items"].as_array().map(|a| a.len()), Some(2));
    assert!(v["next_cursor"].is_string());
    assert!(r.headers.contains_key("ratelimit-remaining"));

    // Keyset pages: following next_cursor never repeats a theorem and ends.
    for first in [
        "/api/v1/theorems?q=prime&limit=3",
        "/api/v1/theorems?limit=40",
        "/api/v1/theorems?field=mathematics&limit=50",
    ] {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut uri = first.to_string();
        for _ in 0..100 {
            let r = a.get(&uri).await;
            assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.body);
            let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
            for it in v["items"].as_array().expect("items") {
                let slug = it["slug"].as_str().expect("slug").to_string();
                assert!(seen.insert(slug.clone()), "{first} repeats {slug}");
            }
            match v["next_cursor"].as_str() {
                Some(c) => uri = format!("{first}&cursor={c}"),
                None => break,
            }
        }
        assert!(seen.len() > 3, "{first} returned {} theorems", seen.len());
    }
    let listed_total: i64 = sqlx::query_scalar(
        "select count(*) from theorems where status in ('verified', 'conditional')",
    )
    .fetch_one(&db.pool)
    .await
    .expect("count");
    let v: serde_json::Value =
        serde_json::from_str(&a.get("/api/v1/theorems").await.body).expect("json");
    assert_eq!(
        v["total"].as_i64(),
        Some(listed_total),
        "the summary views are stale"
    );
    let r = a.get("/api/v1/theorems?q=prime&cursor=bm9wZQ").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.contains("\"next\""), "{}", r.body);
    // A search cursor is not a list cursor.
    let v: serde_json::Value =
        serde_json::from_str(&a.get("/api/v1/theorems?q=prime&limit=2").await.body).expect("json");
    let c = v["next_cursor"].as_str().expect("cursor").to_string();
    assert_eq!(
        a.get(&format!("/api/v1/theorems?cursor={c}")).await.status,
        StatusCode::BAD_REQUEST
    );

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
    assert_eq!(t["kernels"], 6);
    assert_eq!(t["kernel_verdicts"].as_array().map(|k| k.len()), Some(6));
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

    // Auth is checked before deserializing potentially large batch bodies.
    let batch_unauthenticated = a
        .req(
            "POST",
            "/api/v1/verification-batches",
            &[("content-type", "application/json")],
            Some("not json"),
        )
        .await;
    assert_eq!(
        batch_unauthenticated.status,
        axum::http::StatusCode::UNAUTHORIZED
    );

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
        .map(|p| {
            let p = p.replace("{*name}", "{name}").replace("{*path}", "{path}");
            format!("/api/v1{p}")
        })
        .chain(["/api/v1/version".to_string()])
        .collect();
    assert_eq!(
        routed, documented,
        "the API router and the OpenAPI document differ"
    );
    for (method, path) in qed_web::openapi::PATHS {
        let concrete = path
            .replace("{project}", "mathlib")
            .replace("{name}", "Nat.exists_infinite_primes")
            .replace(
                "{path}",
                "leanprover-community/mathlib4/Nat.exists_infinite_primes",
            )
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
    ] {
        assert!(names.contains(n), "tool {n} missing");
    }
    for n in [
        "list_sources",
        "list_projects",
        "get_submission",
        "check_lean",
    ] {
        assert!(!names.contains(n), "retired tool {n} is still offered");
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
    let r = mcp(r#"{"jsonrpc":"2.0","id":5,"method":"resources/read","params":{"uri":"https://qedsquare.com/t/mathlib/Nat.exists_infinite_primes"}}"#).await;
    assert!(
        r.body.contains("# Nat.exists_infinite_primes"),
        "{}",
        r.body
    );

    // Budgets: the theorem page under 50 kB compressed and fast, its query on an index.
    let r = a
        .req(
            "GET",
            "/leanprover-community/mathlib4/Nat.exists_infinite_primes",
            &[("accept-encoding", "br")],
            None,
        )
        .await;
    assert!(
        r.bytes < 50_000,
        "theorem page is {} bytes compressed",
        r.bytes
    );
    let r = a
        .get("/leanprover-community/mathlib4/Nat.exists_infinite_primes")
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.millis < PAGE_BUDGET_MS,
        "theorem page took {} ms",
        r.millis
    );
    for path in [
        "/",
        "/explore",
        "/explore?q=prime",
        "/connect",
        "/toolchains",
    ] {
        let r = a.req("GET", path, &[("accept-encoding", "br")], None).await;
        assert!(r.bytes < 50_000, "{path} is {} bytes compressed", r.bytes);
    }
    let plan: serde_json::Value = sqlx::query_scalar(
        "explain (format json) select * from theorems
         where project_id = (select id from projects where address = 'leanprover-community/mathlib4')
           and name = 'Nat.exists_infinite_primes'",
    )
        .fetch_one(&db.pool)
        .await
        .expect("plan");
    assert!(
        plan.to_string().contains("Index"),
        "theorem lookup does not use an index: {plan}"
    );

    // The busiest lists can be served by the indexes made for them. The seed is too small for
    // the planner to prefer them, so sequential scans are switched off; a query whose shape no
    // longer matches its index then still fails here. The SQL mirrors qed_core::read.
    let mut conn = db.pool.acquire().await.expect("connection");
    for setting in ["set enable_seqscan = off", "set enable_sort = off"] {
        sqlx::query(setting).execute(&mut *conn).await.expect("set");
    }
    let pid: uuid::Uuid = sqlx::query_scalar("select id from projects where slug = 'mathlib'")
        .fetch_one(&mut *conn)
        .await
        .expect("mathlib");
    let plans = [
        ("web_theorems_project_name", format!(
            "select t.id from theorems t where t.status in ('verified', 'conditional') and t.project_id = '{pid}'
               and t.name collate \"C\" > 'Nat.' and t.name collate \"C\" < 'Nat/' and t.name collate \"C\" > 'Nat.A'
             order by t.name collate \"C\" limit 51")),
        ("web_theorems_listed_recent", "select t.id from theorems t where t.status in ('verified', 'conditional')
               and (t.last_verified_at, t.id) < (now(), '00000000-0000-0000-0000-000000000000')
             order by t.last_verified_at desc nulls last, t.id desc limit 51".to_string()),
        ("web_theorems_project_recent", format!("select t.id from theorems t where t.status in ('verified', 'conditional')
               and t.project_id = '{pid}' order by t.last_verified_at desc nulls last, t.id desc limit 51")),
        ("web_theorems_listed_new", "select t.id from theorems t where t.status in ('verified', 'conditional')
               and (t.first_verified_at, t.id) < (now(), '00000000-0000-0000-0000-000000000000')
             order by t.first_verified_at desc nulls last, t.id desc limit 51".to_string()),
        ("web_theorems_project_new", format!("select t.id from theorems t where t.status in ('verified', 'conditional')
               and t.project_id = '{pid}' and t.first_verified_at >= now() - interval '30 days'
             order by t.first_verified_at desc nulls last, t.id desc limit 51")),
        ("web_theorems_name_c", "select t.id from theorems t where t.status in ('verified', 'conditional')
               and t.name collate \"C\" > 'Nat.Prime' and t.name collate \"C\" < 'Nat.Prime\u{10FFFF}'
             order by t.name collate \"C\" limit 50".to_string()),
        ("web_theorems_listed_id|theorems_pkey", "select t.id, p.address, t.name, t.last_verified_at
             from theorems t join projects p on p.id = t.project_id
             where t.status in ('verified', 'conditional') and t.visibility = 'public'
               and t.id >= '00000000-0000-0000-0000-000000000000' order by t.id limit 50000".to_string()),
        ("web_declarations_statement_key", "select d.id from declarations d
             where md5(regexp_replace(trim(leading ': ' from trim(d.type_text)), '\\s+', ' ', 'g')) = md5('x')".to_string()),
        ("theorems_search", "select t.id from theorems t where t.status in ('verified', 'conditional')
               and t.search @@ plainto_tsquery('simple', 'prime') limit 2000".to_string()),
        ("web_declarations_uses", "select d.id from declarations d where d.uses @> array['Nat']::text[] limit 1000".to_string()),
        // The structural lane (qed_core::read::constants and search): candidates by their rare
        // constants, a query's mentions by name and by last part, and the most common count.
        ("statement_shapes_constants", "select sh.declaration_id from statement_shapes sh
             where sh.constants && array['Nat.Prime', 'ZMod']::text[] limit 1000".to_string()),
        ("web_search_constants_key", "select name, last, n::int8 from web_search_constants
             where name = any(array['Nat.Prime']::text[]) or last = any(array['prime']::text[])".to_string()),
        ("web_search_constants_last", "select name, last, n::int8 from web_search_constants
             where name = any(array['Nat.Prime']::text[]) or last = any(array['prime']::text[])".to_string()),
        ("web_search_constants_n", "select greatest(coalesce(max(n), 0), 1)::float8 from web_search_constants".to_string()),
        // Every page under an address: qed_core::read::resolve looks up all its prefixes at once.
        ("projects_address", "select id, address from projects
             where address = any(array['leanprover-community', 'leanprover-community/mathlib4',
                                       'leanprover-community/mathlib4/Nat.Prime.two_le'])
               and visibility = 'public'".to_string()),
    ];
    for (index, sql) in plans {
        let plan: serde_json::Value = sqlx::query_scalar(&format!("explain (format json) {sql}"))
            .fetch_one(&mut *conn)
            .await
            .expect("plan");
        let plan = plan.to_string();
        assert!(
            index.split('|').any(|i| plan.contains(&format!("\"{i}\""))),
            "{index} is not used by: {sql}\n{plan}"
        );
    }
    // The feed's three kinds of event, each read through the index made for it.
    use qed_core::read::feed::{Kind, Scope, plan as feed_plan};
    let someone = uuid::Uuid::new_v4();
    // Each probe names the index it must use: (index, the text its condition holds).
    const PER_PROJECT: (&str, &str) = ("web_theorems_project_listed_new", "project_id =");
    let feed_plans = [
        (
            Kind::Verified,
            Scope::Following(someone),
            vec![
                ("web_projects_repo_owner", ""),
                ("web_projects_owner", ""),
                PER_PROJECT,
            ],
        ),
        (
            Kind::Verified,
            Scope::You(someone),
            vec![
                ("web_projects_repo_owner", ""),
                ("web_projects_owner", ""),
                PER_PROJECT,
            ],
        ),
        (
            Kind::Verified,
            Scope::All,
            vec![
                (
                    "web_theorems_listed_public_new",
                    "ROW(first_verified_at, project_id) <",
                ),
                PER_PROJECT,
            ],
        ),
        // Checked again starts from the scope's projects: each one's newest builds, and each
        // build's newest runs. It never walks every run of QED.
        (
            Kind::CheckedAgain,
            Scope::Following(someone),
            vec![
                ("web_projects_repo_owner", ""),
                ("web_projects_owner", ""),
                ("web_builds_project_recent", "created_at <="),
                ("web_verifications_build_recent", "build_id ="),
                (
                    "web_theorems_project_listed_new",
                    "first_verified_at < v.started_at",
                ),
            ],
        ),
        (
            Kind::CheckedAgain,
            Scope::You(someone),
            vec![
                ("web_projects_repo_owner", ""),
                ("web_projects_owner", ""),
                ("web_builds_project_recent", "created_at <="),
                ("web_verifications_build_recent", "build_id ="),
                (
                    "web_theorems_project_listed_new",
                    "first_verified_at < v.started_at",
                ),
            ],
        ),
        (
            Kind::Followed,
            Scope::You(someone),
            vec![("web_follows_identity_recent", "identity_id =")],
        ),
        (
            Kind::Followed,
            Scope::Following(someone),
            vec![("web_follows_identity_recent", "identity_id =")],
        ),
    ];
    for (kind, scope, probes) in feed_plans {
        let plan = feed_plan(&mut conn, kind, scope).await.expect("feed plan");
        let scans = index_scans(&plan);
        for (index, cond) in probes {
            assert!(
                scans.iter().any(|(i, c)| i == index && c.contains(cond)),
                "{kind:?} for {scope:?} has no scan of {index} on {cond:?}: {scans:#?}"
            );
            if !cond.is_empty() {
                for (i, c) in &scans {
                    assert!(
                        !c.contains(cond)
                            || i == index
                            || cond == "project_id =" && !c.contains("first_verified_at"),
                        "{kind:?} for {scope:?} reads {cond:?} through {i}, not {index}"
                    );
                }
            }
        }
        let scanned = seq_scans(&plan);
        assert!(
            scanned.is_empty(),
            "{kind:?} for {scope:?} scans {scanned:?}:\n{plan}"
        );
        if kind == Kind::CheckedAgain {
            assert!(
                !scans.iter().any(|(i, _)| i == "web_verifications_finished"),
                "{kind:?} for {scope:?} walks every run of QED: {scans:#?}"
            );
        }
    }
    // A profile's numbers, activity and most used results: per project, never over every
    // result or project.
    use qed_core::read::owners::{Read, plan as profile_plan};
    let profile_plans = [
        (
            Read::Summary,
            vec![
                "web_projects_repo_owner",
                "web_projects_owner",
                "web_project_stats_key",
                "web_project_usage_key",
                "web_project_checks_key",
            ],
        ),
        (
            Read::First,
            vec!["web_projects_repo_owner", "web_project_days_key"],
        ),
        (
            Read::Days,
            vec!["web_projects_repo_owner", "web_project_days_key"],
        ),
        (
            Read::MostUsed,
            vec![
                "web_project_usage_key",
                "web_theorems_listed_id|theorems_pkey",
            ],
        ),
        (Read::Results, vec!["web_theorems_listed_id|theorems_pkey"]),
        (
            Read::Uses,
            vec![
                "theorems_pkey|web_theorems_listed_id",
                "web_usage_stats_key",
            ],
        ),
        (
            Read::Projects,
            vec!["web_projects_repo_owner", "web_projects_owner"],
        ),
        (Read::Checked, vec!["web_project_checks_key"]),
    ];
    for (read, indexes) in profile_plans {
        let plan = profile_plan(&mut conn, read, "leanprover-community", someone)
            .await
            .expect("profile plan");
        let scans = index_scans(&plan);
        for index in indexes {
            assert!(
                scans.iter().any(|(i, _)| index.split('|').any(|x| x == i)),
                "{read:?} does not use {index}: {scans:#?}"
            );
        }
        let scanned = seq_scans(&plan);
        assert!(scanned.is_empty(), "{read:?} scans {scanned:?}:\n{plan}");
    }
    // The people lists: followers are read newest first through an index, so a page never sorts
    // every follower; the follows of one account are at most MAX_FOLLOWS rows of follows_pkey.
    // Three hundred accounts that follow ten each give the planner the statistics of a real site.
    for sql in [
        "insert into identities (kind, handle, display_name)
         select 'person', 'qed:plan-' || n, 'Plan ' || n from generate_series(1, 300) n",
        "insert into follows (follower_id, handle, identity_id, created_at)
         select f.id, substr(t.handle, 5), t.id, now() - make_interval(mins => k)
         from generate_series(1, 300) n cross join generate_series(1, 10) k
         join identities f on f.handle = 'qed:plan-' || n
         join identities t on t.handle = 'qed:plan-' || ((n + k) % 300 + 1)",
        "insert into follows (follower_id, handle, created_at)
         select f.id, 'leanprover-community', now() - make_interval(mins => n)
         from generate_series(1, 300) n join identities f on f.handle = 'qed:plan-' || n",
        "analyze follows",
        "analyze identities",
    ] {
        sqlx::query(sql).execute(&mut *conn).await.expect(sql);
    }
    // The left column of Home: each project's newest builds and candidates, never its history.
    // Recent runs reads the account's projects; the latest run of each shown project reads it
    // by id.
    let (recent, latest) =
        qed_core::read::verifications::plan_recent_for(&mut conn, "leanprover-community", someone)
            .await
            .expect("runs plan");
    for (what, plan, first) in [
        (
            "recent runs",
            recent,
            vec!["web_projects_repo_owner", "web_projects_owner"],
        ),
        ("latest runs", latest, vec!["projects_pkey"]),
    ] {
        let scans = index_scans(&plan);
        for index in first.into_iter().chain([
            "web_builds_project_recent",
            "web_candidates_project_recent",
            "web_candidates_project_waiting",
            "web_verifications_build_recent",
            "verifications_candidate",
        ]) {
            assert!(
                scans.iter().any(|(i, _)| i == index),
                "Home's {what} do not use {index}: {scans:#?}"
            );
        }
        let scanned = seq_scans(&plan);
        assert!(
            scanned.is_empty(),
            "Home's {what} scan {scanned:?}:\n{plan}"
        );
    }
    // Project pages: a run address is a range of the primary key (the seed has too few runs of
    // the engine for the planner to show it on `runs` too); the Lake projects of a repository
    // are read by the repository part of their key; a project's runs are one page of their own
    // index (`a_page_of_runs_costs_one_page_at_any_history` has the case of a long history).
    let (prefix, project_runs) = qed_core::read::verifications::plan_project_runs(&mut conn, pid)
        .await
        .expect("run plans");
    let repository = qed_core::read::registry::plan_repository_projects(&mut conn, pid)
        .await
        .expect("repository plan");
    for (what, plan, indexes) in [
        ("a run address", prefix, vec!["verifications_pkey"]),
        (
            "a project's runs",
            project_runs,
            vec!["web_project_runs_recent", "verifications_pkey"],
        ),
        (
            "a repository's projects",
            repository,
            vec!["projects_pkey", "web_projects_repository"],
        ),
    ] {
        let scans = index_scans(&plan);
        for index in indexes {
            assert!(
                scans.iter().any(|(i, _)| i == index),
                "{what} does not use {index}: {scans:#?}"
            );
        }
        let scanned = seq_scans(&plan);
        assert!(scanned.is_empty(), "{what} scans {scanned:?}:\n{plan}");
    }
    use qed_core::db::follows::{Read as People, plan as people_plan};
    let people_plans = [
        (
            People::Followers,
            "web_follows_identity_recent",
            "identity_id =",
        ),
        (
            People::OwnerFollowers,
            "web_follows_handle_page",
            "handle =",
        ),
        (People::Following, "follows_pkey", "follower_id ="),
        (People::Suggestions, "web_owner_stats_verified", ""),
    ];
    for (read, index, cond) in people_plans {
        let plan = people_plan(&mut conn, read, someone, "leanprover-community", "plan-7")
            .await
            .expect("people plan");
        let scans = index_scans(&plan);
        assert!(
            scans.iter().any(|(i, c)| i == index && c.contains(cond)),
            "{read:?} has no scan of {index} on {cond:?}: {scans:#?}"
        );
        let scanned = seq_scans(&plan);
        assert!(scanned.is_empty(), "{read:?} scans {scanned:?}:\n{plan}");
        if matches!(read, People::Suggestions) {
            assert!(
                scans
                    .iter()
                    .any(|(i, c)| i == "web_follows_identity_recent" && c.contains("identity_id =")),
                "suggestions read who follows the account through its index: {scans:#?}"
            );
        }
        if !matches!(read, People::Following | People::Suggestions) {
            assert!(
                !plan.contains("\"Node Type\":\"Sort\""),
                "{read:?} sorts before the limit:\n{plan}"
            );
        }
    }
    drop(conn);

    db.drop().await;
}

/// The index scans of a JSON query plan (one or more, concatenated): each index with its
/// condition.
fn index_scans(plans: &str) -> Vec<(String, String)> {
    fn walk(v: &serde_json::Value, out: &mut Vec<(String, String)>) {
        match v {
            serde_json::Value::Object(m) => {
                if let Some(i) = m.get("Index Name").and_then(|i| i.as_str()) {
                    let cond = m.get("Index Cond").and_then(|c| c.as_str()).unwrap_or("");
                    out.push((i.to_string(), cond.to_string()));
                }
                m.values().for_each(|x| walk(x, out));
            }
            serde_json::Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    let stream = serde_json::Deserializer::from_str(plans).into_iter::<serde_json::Value>();
    for v in stream.flatten() {
        walk(&v, &mut out);
    }
    out
}

/// The scans below a Sort that no Limit stops: a sort of everything before the limit.
fn unlimited_sorts(plans: &str) -> Vec<String> {
    fn walk(v: &serde_json::Value, sorted: bool, limited: bool, out: &mut Vec<String>) {
        let kind = v.get("Node Type").and_then(|t| t.as_str()).unwrap_or("");
        let (sorted, limited) = match kind {
            "Sort" => (true, false),
            "Limit" => (sorted, true),
            _ => (sorted, limited),
        };
        if kind.ends_with("Scan") && kind != "Subquery Scan" && sorted && !limited {
            let rel = v.get("Relation Name").and_then(|r| r.as_str());
            out.push(format!("{kind} on {}", rel.unwrap_or("?")));
        }
        if let Some(children) = v.get("Plans").and_then(|p| p.as_array()) {
            for c in children {
                walk(c, sorted, limited, out);
            }
        }
    }
    let mut out = Vec::new();
    for v in serde_json::Deserializer::from_str(plans)
        .into_iter::<serde_json::Value>()
        .flatten()
    {
        for entry in v.as_array().into_iter().flatten() {
            walk(&entry["Plan"], false, false, &mut out);
        }
    }
    out
}

/// The tables a JSON query plan (one or more, concatenated) reads by a sequential scan.
fn seq_scans(plans: &str) -> Vec<String> {
    fn walk(v: &serde_json::Value, out: &mut Vec<String>) {
        match v {
            serde_json::Value::Object(m) => {
                if m.get("Node Type").and_then(|t| t.as_str()) == Some("Seq Scan") {
                    let table = m.get("Relation Name").and_then(|r| r.as_str());
                    out.push(table.unwrap_or("?").to_string());
                }
                m.values().for_each(|x| walk(x, out));
            }
            serde_json::Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    let stream = serde_json::Deserializer::from_str(plans).into_iter::<serde_json::Value>();
    for v in stream.flatten() {
        walk(&v, &mut out);
    }
    out
}

/// A page of a project's runs reads one page of `web_project_runs_recent`, with no sort and no
/// sequential scan, when the project has thousands of builds, each with runs, and candidates with
/// runs of their own. The pages follow each other without a gap or a repeat.
#[tokio::test]
async fn a_page_of_runs_costs_one_page_at_any_history() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let _app = app(&db.pool).await;
    let pool = &db.pool;
    let pid: uuid::Uuid = sqlx::query_scalar("select id from projects where slug = 'mathlib'")
        .fetch_one(pool)
        .await
        .expect("mathlib");
    // 3,000 builds, two runs each, then 500 candidate runs, all copied from a sealed run.
    sqlx::query(
        "insert into builds (project_id, commit, environment_id, toolchain, created_at)
         select $1, 'many-' || g, b.environment_id, b.toolchain, now() - g * interval '1 hour'
         from generate_series(1, 3000) g,
              (select environment_id, toolchain from builds where project_id = $1 limit 1) b",
    )
    .bind(pid)
    .execute(pool)
    .await
    .expect("builds");
    sqlx::query(
        "insert into verifications (build_id, environment_id, verifier_version, started_at,
                                    finished_at, result, kernels, stats, attestation,
                                    attestation_sha256)
         select b.id, b.environment_id, t.verifier_version, b.created_at + k * interval '1 minute',
                b.created_at + k * interval '1 minute' + interval '30 seconds', t.result, t.kernels,
                t.stats, t.attestation, md5(b.id::text || k)
         from builds b cross join generate_series(0, 1) k,
              (select * from verifications where runner = 'qed' and result = 'pass'
               order by finished_at desc limit 1) t
         where b.project_id = $1 and b.commit like 'many-%'",
    )
    .bind(pid)
    .execute(pool)
    .await
    .expect("build runs");
    sqlx::query(
        "with c as (
             insert into candidates (source_id, external_id, kind, project_id, payload, state)
             select s.id, 'many-' || g, 'pair', $1, jsonb_build_object('commit', 'c' || g), 'verified'
             from generate_series(1, 500) g, (select id from sources limit 1) s
             returning id, external_id)
         insert into verifications (candidate_id, verifier_version, started_at, finished_at,
                                    result, kernels, stats, attestation, attestation_sha256)
         select c.id, t.verifier_version, now() - interval '3 days', now() - interval '3 days'
                + split_part(c.external_id, '-', 2)::int * interval '1 second', t.result,
                t.kernels, t.stats, t.attestation, md5(c.id::text)
         from c, (select * from verifications where runner = 'qed' and result = 'pass'
                  order by finished_at desc limit 1) t",
    )
    .bind(pid)
    .execute(pool)
    .await
    .expect("candidate runs");
    sqlx::query("analyze").execute(pool).await.expect("analyze");

    let mut conn = pool.acquire().await.expect("a connection");
    let (_, plan) = qed_core::read::verifications::plan_project_runs(&mut conn, pid)
        .await
        .expect("plan");
    let scans = index_scans(&plan);
    assert!(
        scans
            .iter()
            .any(|(i, c)| i == "web_project_runs_recent" && c.contains("finished_at")),
        "the cursor is not in the index condition: {scans:#?}\n{plan}"
    );
    // `environments` holds one row per toolchain and build environment: reading it whole is the
    // cheapest join.
    let scanned: Vec<String> = seq_scans(&plan)
        .into_iter()
        .filter(|t| t != "environments")
        .collect();
    assert!(
        scanned.is_empty(),
        "sequential scans of {scanned:?}:\n{plan}"
    );
    assert!(
        !plan.contains("\"Sort\""),
        "the runs are sorted, not read in order:\n{plan}"
    );

    // Two pages in a row: newest first, and the second starts after the first.
    let first = qed_core::read::verifications::of_project(pool, pid, None, 30)
        .await
        .expect("first page");
    assert_eq!(first.len(), 30);
    let last = first.last().expect("a run");
    let second =
        qed_core::read::verifications::of_project(pool, pid, Some((last.finished_at, last.id)), 30)
            .await
            .expect("second page");
    assert_eq!(second.len(), 30);
    let all: Vec<_> = first.iter().chain(&second).collect();
    assert!(
        all.windows(2)
            .all(|w| (w[0].finished_at, w[0].id) > (w[1].finished_at, w[1].id)),
        "the runs are not newest first without repeats"
    );
    // A candidate's run is listed with the candidate's commit.
    let older = qed_core::read::verifications::of_project(
        pool,
        pid,
        Some((
            chrono::Utc::now() - chrono::Duration::hours(72) + chrono::Duration::seconds(600),
            uuid::Uuid::max(),
        )),
        1,
    )
    .await
    .expect("a candidate's run");
    assert_eq!(older[0].commit.as_deref(), Some("c500"));
}

/// UX3-3: an axiom is explained as `native_decide`'s only when the compiler made it. A source can
/// write an axiom with that name; the page then says the source declares it.
#[tokio::test]
async fn only_the_compilers_axiom_reads_as_native_decide() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let pool = &db.pool;
    let (slug, decl, ax): (String, uuid::Uuid, String) = sqlx::query_as(
        "select t.slug, d.id, x from theorems t
           join declarations d on d.id = t.latest_declaration_id, unnest(d.axioms) x
          where x like '%.native_decide.ax_%' and t.visibility = 'public' limit 1",
    )
    .fetch_one(pool)
    .await
    .expect("a theorem proved with native_decide");
    let address = theorem_page(pool, &slug).await;
    let page = || async { a.get(&address).await.body };
    const NATIVE: &str = "The proof uses native_decide";
    const OWN: &str = "source declares this axiom.";
    let p = page().await;
    assert!(
        p.contains(NATIVE) && !p.contains(OWN),
        "the compiler's axiom"
    );

    let set = |sql: &'static str| {
        let ax = ax.clone();
        async move {
            sqlx::query(sql)
                .bind(decl)
                .bind(ax)
                .execute(pool)
                .await
                .expect("update");
        }
    };
    // Written before the theorem that uses it, as a source must.
    set("update declarations set line = 3 where id = $1 and $2 <> ''").await;
    let p = page().await;
    assert!(
        p.contains(OWN) && !p.contains(NATIVE),
        "an axiom before its user"
    );
    // Named after an earlier declaration, which cannot use it.
    set("update declarations set line = 1, uses = '{}' where id = $1 and $2 <> ''").await;
    let p = page().await;
    assert!(
        p.contains(OWN) && !p.contains(NATIVE),
        "a parent that does not use it"
    );
    // Inside the theorem and used by it, with another statement.
    set("update declarations set uses = array[$2] where id = $1").await;
    sqlx::query("update declarations set type_text = '2 + 2 = 5' where name = $1")
        .bind(&ax)
        .execute(pool)
        .await
        .expect("statement");
    let p = page().await;
    assert!(p.contains(OWN) && !p.contains(NATIVE), "another statement");
    db.drop().await;
}

#[test]
fn every_top_level_route_is_reserved() {
    use qed_core::names;
    let source = include_str!("../src/lib.rs");
    let block = source
        .split(".route(\"/\", get(pages::home::get))")
        .nth(1)
        .and_then(|s| s.split(".fallback(fallback)").next())
        .expect("page router block");
    let mut firsts: std::collections::BTreeSet<String> = block
        .split(".route(")
        .skip(1)
        .filter_map(|s| s.trim_start().strip_prefix('"')?.split('"').next())
        .filter_map(|p| p.trim_start_matches('/').split('/').next())
        .filter(|s| !s.is_empty() && !s.starts_with('{'))
        .map(str::to_string)
        .collect();
    assert!(firsts.len() > 20, "parsed {firsts:?}");
    for extra in [
        "api",
        "internal",
        "metrics",
        "healthz",
        "static",
        ".well-known",
        "workspace",
    ] {
        firsts.insert(extra.to_string());
    }
    for first in &firsts {
        assert!(
            names::is_reserved(first),
            "{first} is routed but not reserved"
        );
        // A route `X.md` is the Markdown of the page `X`, so `X` is a page of QED too.
        if let Some(stem) = first.strip_suffix(".md") {
            assert!(
                names::is_reserved(stem),
                "{first} is routed but {stem} is not reserved"
            );
        }
    }
    for name in
        "settings admin api new login signup docs blog help support security terms privacy home"
            .split(' ')
    {
        assert!(names::RESERVED.contains(&name), "{name} must be reserved");
    }
}

/// The server time one page may take on the seeded database, for list pages, profiles and Home.
const PAGE_BUDGET_MS: u128 = 1500;

/// 120 projects of three results each, to be given to one account: a profile much heavier than
/// the seeded ones.
async fn seed_heavy(pool: &sqlx::PgPool) {
    sqlx::query(
        "do $$
         declare pid uuid; k int;
         begin
           create temp table t0 as select * from theorems
             where project_id = (select id from projects where slug = 'mathlib') limit 3;
           for k in 1..120 loop
             insert into projects (slug, source_id, name, fields, repo_key, repo_url)
             select 'heavy-' || k, source_id, 'heavy-' || k, fields,
                    'github.com/heavy-' || k || '/x', 'https://github.com/heavy-' || k || '/x'
             from projects where slug = 'mathlib' returning id into pid;
             create temp table t1 as select * from t0;
             update t1 set id = gen_random_uuid(), project_id = pid,
                 slug = 'heavy-' || k || '/' || name || '.hv', name = name || '.hv';
             insert into theorems select * from t1;
             drop table t1;
           end loop;
         end $$",
    )
    .execute(pool)
    .await
    .expect("heavy projects");
}

/// Profiles are listed in the sitemap at their own address, and only once QED verified a result:
/// owners, accounts that claimed one, and accounts that published a verified project themselves.
/// The profile and the signed-in home stay within the page and server-time budgets.
#[tokio::test]
async fn profiles_in_the_sitemap_and_within_budget() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;

    // Accounts: one claims a listed owner, one published a verified project, one published only a
    // conditional result, and one has nothing.
    let mut ids = std::collections::BTreeMap::new();
    for handle in ["ada-sm", "native-sm", "cond-sm", "idle-sm"] {
        let id: uuid::Uuid = sqlx::query_scalar(
            "insert into identities (kind, handle, display_name) values ('person', $1, $2) returning id",
        )
        .bind(format!("qed:{handle}"))
        .bind(handle)
        .fetch_one(&db.pool)
        .await
        .expect("identity");
        ids.insert(handle, id);
    }
    sqlx::query("insert into owner_claims (login, identity_id, github_id) values ('leanprover-community', $1, '7')")
        .bind(ids["ada-sm"])
        .execute(&db.pool)
        .await
        .expect("claim");
    for (slug, who) in [
        ("qed-dev-examples", "native-sm"),
        ("qed-dev-native", "cond-sm"),
    ] {
        sqlx::query("update projects set owner_id = $1 where slug = $2")
            .bind(ids[who])
            .bind(slug)
            .execute(&db.pool)
            .await
            .expect("owner");
    }
    let heavy: uuid::Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', 'qed:heavy-sm', 'Heavy') returning id",
    )
    .fetch_one(&db.pool)
    .await
    .expect("heavy identity");
    seed_heavy(&db.pool).await;
    sqlx::query("update projects set owner_id = $1 where slug like 'heavy-%'")
        .bind(heavy)
        .execute(&db.pool)
        .await
        .expect("heavy owner");
    qed_core::read::stats::refresh(&db.pool)
        .await
        .expect("refresh");
    qed_core::read::stats::refresh_slow(&db.pool)
        .await
        .expect("refresh");

    let all = sitemap_profiles(&a).await;
    for want in [
        "/leanprover-community</loc>",
        "/ada-sm</loc>",
        "/native-sm</loc>",
        "/heavy-sm</loc>",
    ] {
        assert!(all.contains(want), "sitemap lacks {want}");
    }
    // No verified result, or conditional results only: not listed, and the page is not indexed.
    for handle in ["idle-sm", "cond-sm"] {
        assert!(!all.contains(&format!("/{handle}<")), "{handle} is listed");
        let r = a.get(&format!("/{handle}")).await;
        assert!(
            r.body.contains("<meta name=\"robots\" content=\"noindex"),
            "/{handle} is indexable"
        );
    }
    let pages = a.get("/sitemaps/pages.xml").await;
    assert!(!pages.body.contains("/ada-sm"), "pages.xml lists profiles");
    for loc in all.split("<loc>").skip(1) {
        let url = loc.split("</loc>").next().unwrap_or("");
        let path = url.trim_start_matches("https://qedsquare.com");
        if let Some(login) = path.strip_prefix("/@") {
            assert!(
                qed_core::names::is_reserved(login),
                "{path} is listed at /@ but {login} is not reserved"
            );
        }
    }

    // Shards: three profiles per file reach every profile once, with no gap between files.
    let every = qed_core::read::owners::indexed_handles(&db.pool, "", None, 1000)
        .await
        .expect("handles");
    let bounds = qed_core::read::owners::indexed_bounds(&db.pool, 3)
        .await
        .expect("bounds");
    assert_eq!(bounds.len(), every.len().div_ceil(3));
    let mut joined = vec![];
    for (i, from) in bounds.iter().enumerate() {
        joined.extend(
            qed_core::read::owners::indexed_handles(
                &db.pool,
                if i == 0 { "" } else { from },
                bounds.get(i + 1).map(String::as_str),
                1000,
            )
            .await
            .expect("shard"),
        );
    }
    assert_eq!(joined, every, "shards drop or repeat a profile");
    let missing = a.get("/sitemaps/profiles-99.xml").await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    // Project pages that list a theorem are in their own shards, each at its canonical address,
    // and a project page in a shard is indexable.
    let index = a.get("/sitemap.xml").await;
    assert!(
        index.body.contains("/sitemaps/projects-1.xml"),
        "{}",
        index.body
    );
    let projects = a.get("/sitemaps/projects-1.xml").await;
    assert_eq!(projects.status, StatusCode::OK);
    assert!(
        projects
            .body
            .contains("<loc>https://qedsquare.com/leanprover-community/mathlib4</loc>"),
        "{}",
        projects.body
    );
    for loc in projects.body.split("<loc>").skip(1) {
        let url = loc.split("</loc>").next().unwrap_or("");
        let path = url.trim_start_matches("https://qedsquare.com");
        let page = a.get(path).await;
        assert_eq!(page.status, StatusCode::OK, "{path}");
        assert!(
            page.body
                .contains(&format!("<link rel=\"canonical\" href=\"{url}\"")),
            "{path} is not its own canonical address"
        );
        assert!(
            !page
                .body
                .contains("<meta name=\"robots\" content=\"noindex"),
            "{path} is listed but not indexable"
        );
    }
    let every = qed_core::read::registry::indexed_addresses(&db.pool, "", None, 1000)
        .await
        .expect("addresses");
    assert_eq!(projects.body.matches("<loc>").count(), every.len());
    let bounds = qed_core::read::registry::indexed_address_bounds(&db.pool, 2)
        .await
        .expect("bounds");
    let mut joined = vec![];
    for (i, from) in bounds.iter().enumerate() {
        joined.extend(
            qed_core::read::registry::indexed_addresses(
                &db.pool,
                if i == 0 { "" } else { from },
                bounds.get(i + 1).map(String::as_str),
                1000,
            )
            .await
            .expect("shard"),
        );
    }
    assert_eq!(joined, every, "shards drop or repeat a project");
    let missing = a.get("/sitemaps/projects-99.xml").await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    // The query reads indexed sources and stops at its limit; it never reads every account.
    let mut conn = db.pool.acquire().await.expect("connection");
    sqlx::query("analyze")
        .execute(&mut *conn)
        .await
        .expect("analyze");
    // Sorting off: the query must get its order from the indexes, or the plan is not the one a
    // large site would run.
    for setting in ["set enable_seqscan = off", "set enable_sort = off"] {
        sqlx::query(setting)
            .execute(&mut *conn)
            .await
            .expect("setting");
    }
    let plan = qed_core::read::owners::indexed_handles_plan(&mut conn, 45_000)
        .await
        .expect("plan");
    let scans = index_scans(&plan);
    for index in ["web_owner_stats_key", "identities_handle_key"] {
        assert!(
            scans.iter().any(|(i, _)| i == index),
            "no scan of {index}: {scans:#?}"
        );
    }
    assert!(
        seq_scans(&plan).is_empty(),
        "the sitemap query scans {:?}:\n{plan}",
        seq_scans(&plan)
    );
    assert!(
        plan.matches("\"Node Type\":\"Limit\"").count() >= 4,
        "the query and each branch stop at the limit:\n{plan}"
    );
    drop(conn);
    assert_eq!(
        unlimited_sorts(&plan),
        Vec::<String>::new(),
        "the sitemap query sorts a full set before a limit:\n{plan}"
    );

    // Budgets: HTML under 48 KB, and a server time within the page budget.
    for path in [
        "/leanprover-community",
        "/leanprover-community?tab=results",
        "/leanprover-community?tab=projects",
        "/heavy-sm",
        "/heavy-sm?tab=projects",
        "/heavy-sm?tab=results",
        "/ada-sm",
    ] {
        let r = a.get(path).await;
        assert_eq!(r.status, StatusCode::OK, "{path}");
        assert!(r.bytes < 49_152, "{path} is {} bytes", r.bytes);
        assert!(r.millis < PAGE_BUDGET_MS, "{path} took {} ms", r.millis);
    }
    let secret = qed_core::sha256_hex(b"budget-token");
    qed_core::db::signin::start_session(
        &db.pool,
        heavy,
        &qed_core::sha256_hex(b"budget-token"),
        &qed_core::sha256_hex(secret.as_bytes()),
        None,
    )
    .await
    .expect("session");
    let cookie = format!("__Host-qed-workspace={secret}");
    let r = a
        .req(
            "GET",
            "/",
            &[("accept", "text/html"), ("cookie", &cookie)],
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.headers[header::CACHE_CONTROL], "private, no-store");
    assert!(r.body.contains("aria-label=\"Your work\""));
    assert!(r.bytes < 49_152, "signed-in home is {} bytes", r.bytes);
    assert!(
        r.millis < PAGE_BUDGET_MS,
        "signed-in home took {} ms",
        r.millis
    );

    db.drop().await;
}

/// The search fields with suggestions in a page, and how many of them are in its header.
fn suggest_fields(body: &str) -> (usize, usize) {
    let all = body.matches(" data-suggest").count();
    let header = body
        .split("<header")
        .skip(1)
        .map(|h| {
            h.split("</header>")
                .next()
                .unwrap_or("")
                .matches(" data-suggest")
                .count()
        })
        .sum();
    (all, header)
}

/// One search field on every page: the header's on document pages, the page's own on explore and
/// the signed-in home, never both.
#[tokio::test]
async fn one_search_field_on_every_page() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;

    for path in ["/about", "/connect", "/press"] {
        let r = a.get(path).await;
        assert_eq!(suggest_fields(&r.body), (1, 1), "{path}");
        assert!(r.body.contains("placeholder=\"Search theorems\""), "{path}");
        assert!(
            r.body
                .contains("<kbd class=\"sf-key\" aria-hidden=\"true\">/</kbd>"),
            "{path}"
        );
        assert!(
            r.body
                .contains("action=\"/explore\" method=\"get\" role=\"search\""),
            "{path}"
        );
    }
    let r = a.get("/explore?q=prime&sort=used").await;
    assert_eq!(suggest_fields(&r.body), (1, 0), "/explore");
    assert!(r.body.contains("id=\"xq\""));
    assert!(r.body.contains("value=\"prime\""));
    assert!(
        r.body
            .contains("<input type=\"hidden\" name=\"sort\" value=\"used\">")
    );

    let id: uuid::Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', 'qed:search-sm', 'Search') returning id",
    )
    .fetch_one(&db.pool)
    .await
    .expect("identity");
    let secret = qed_core::sha256_hex(b"search-token");
    qed_core::db::signin::start_session(
        &db.pool,
        id,
        &qed_core::sha256_hex(b"search-token"),
        &qed_core::sha256_hex(secret.as_bytes()),
        None,
    )
    .await
    .expect("session");
    let cookie = format!("__Host-qed-workspace={secret}");
    let r = a
        .req(
            "GET",
            "/",
            &[("accept", "text/html"), ("cookie", &cookie)],
            None,
        )
        .await;
    assert!(r.body.contains("aria-label=\"Your work\""));
    assert_eq!(suggest_fields(&r.body), (1, 0), "signed-in home");

    db.drop().await;
}
