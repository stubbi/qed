//! Helpers shared by the integration tests: a fresh seeded database per test and an in-process
//! router to send requests to.
#![allow(dead_code)]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use qed_web::config::Config;
use qed_web::state::AppState;
use sqlx::PgPool;
use tower::ServiceExt;

pub struct Db {
    pub admin: String,
    pub name: String,
    pub pool: PgPool,
}

pub async fn fresh_db() -> Option<Db> {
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
    pub async fn drop(self) {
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

pub struct App {
    pub router: Router,
}

pub struct Resp {
    pub status: StatusCode,
    pub headers: axum::http::HeaderMap,
    pub body: String,
    pub bytes: usize,
    pub millis: u128,
}

impl App {
    pub async fn req(
        &self,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Resp {
        self.req_bytes(
            method,
            uri,
            headers,
            body.map(|s| s.as_bytes().to_vec()).unwrap_or_default(),
        )
        .await
    }

    /// Like [`App::req`], with a body that is not text.
    pub async fn req_bytes(
        &self,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Vec<u8>,
    ) -> Resp {
        let mut b = Request::builder().method(method).uri(uri);
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("host"))
        {
            b = b.header(header::HOST, "qedsquare.com");
        }
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let req = b.body(Body::from(body)).expect("request");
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
    pub async fn get(&self, uri: &str) -> Resp {
        self.req("GET", uri, &[("accept", "text/html")], None).await
    }
}

/// The Lean toolchain in the development fixtures.
pub const TOOLCHAIN: &str = "leanprover/lean4:v4.36.0";

/// The site on a freshly seeded database.
pub async fn app(pool: &PgPool) -> App {
    app_with(pool, |_| {}).await
}

/// The seeded app, with its state changed by `f` before the router is built.
pub async fn app_with(pool: &PgPool, f: impl FnOnce(&mut AppState)) -> App {
    seed(pool).await;
    app_seeded(pool, f).await
}

/// Seed the development fixtures, once per database.
pub async fn seed(pool: &PgPool) {
    qed_web::seed::run(
        pool,
        &qed_web::seed::Options {
            pairs_path: None,
            reset: false,
        },
    )
    .await
    .expect("seed");
    sqlx::query("vacuum analyze")
        .execute(pool)
        .await
        .expect("vacuum");
}

/// A pool on the same database whose connections act as the site's access role, as the site's
/// login does in production (migrations/0401_access_roles.sql).
pub async fn web_pool(pool: &PgPool) -> PgPool {
    let options = (*pool.connect_options())
        .clone()
        .options([("role", "qed_web_access")]);
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
        .expect("connect as qed_web_access")
}

/// The app on an already seeded database, with its state changed by `f`. It acts as the site's
/// access role, so a page or an API call that needs a privilege the site lacks fails here.
pub async fn app_seeded(pool: &PgPool, f: impl FnOnce(&mut AppState)) -> App {
    let mut st = AppState::new(web_pool(pool).await, Config::for_tests("unused"));
    f(&mut st);
    let st = Arc::new(st);
    st.set_fixtures(true);
    App {
        router: qed_web::app(st),
    }
}

pub fn attr<'a>(html: &'a str, start: &str) -> Option<&'a str> {
    let i = html.find(start)? + start.len();
    let rest = &html[i..];
    rest.find('"').map(|j| &rest[..j])
}

/// Links on a page to the given prefix, as paths.
pub fn links(html: &str, prefix: &str) -> BTreeSet<String> {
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

pub fn check_head(path: &str, r: &Resp, indexable: bool) {
    assert_eq!(r.status, StatusCode::OK, "{path} answered {}", r.status);
    let html = &r.body;
    let title = html
        .split("<title>")
        .nth(1)
        .and_then(|s| s.split("</title>").next())
        .unwrap_or("");
    assert!(!title.trim().is_empty(), "{path} has no title");
    // AGENTS.md, "Search and agents": `{thing} · {context} · QED`, the site name last and once.
    let title = unescape(title);
    assert!(
        title == "QED" || title.ends_with(" · QED"),
        "{path}: the title {title:?} does not end with \" · QED\""
    );
    for bad in [" | ", " - ", " — ", " – "] {
        assert!(
            !title.contains(bad),
            "{path}: the title {title:?} uses {bad:?}"
        );
    }
    let canonical = attr(html, "<link rel=\"canonical\" href=\"").unwrap_or("");
    assert!(
        canonical.starts_with("https://qedsquare.com/"),
        "{path} has canonical {canonical:?}"
    );
    let desc = attr(html, "<meta name=\"description\" content=\"").unwrap_or("");
    assert!(desc.len() >= 40, "{path} has a short description: {desc:?}");
    let desc_chars = unescape(desc).chars().count();
    assert!(
        desc_chars <= 160,
        "{path} has a description of {desc_chars} characters: {desc:?}"
    );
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
    for node in v["@graph"].as_array().into_iter().flatten() {
        let ty = &node["@type"];
        if ty == "Article" || ty == "TechArticle" {
            for key in ["headline", "datePublished", "dateModified", "author"] {
                assert!(!node[key].is_null(), "{path}: {ty} has no {key}");
            }
        }
    }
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
        let chars = title.chars().count();
        assert!(
            chars <= 60 || title.matches(" · ").count() == 1,
            "{path}: the title {title:?} is long and should drop its context"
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

/// The HTML entities askama writes, decoded, so lengths count characters a reader sees.
pub fn unescape(s: &str) -> String {
    s.replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&lt;", "<")
        .replace("&#60;", "<")
        .replace("&#62;", ">")
        .replace("&gt;", ">")
        .replace("&#38;", "&")
        .replace("&amp;", "&")
}

/// Every profile URL the sitemap index lists, read through its numbered files.
pub async fn sitemap_profiles(a: &App) -> String {
    let index = a.get("/sitemap.xml").await;
    let mut all = String::new();
    for loc in index.body.split("<loc>").skip(1) {
        let url = loc.split("</loc>").next().unwrap_or("");
        if url.contains("/sitemaps/profiles-") {
            let path = url.trim_start_matches("https://qedsquare.com");
            let r = a.get(path).await;
            assert_eq!(r.status, axum::http::StatusCode::OK, "{path}");
            all.push_str(&r.body);
        }
    }
    all
}

/// The page path of the theorem with this slug (`project/Lean.Name`): its project's address and
/// its name (`qed_core::address::theorem_path`).
pub async fn theorem_page(pool: &PgPool, slug: &str) -> String {
    let (address, name): (String, String) = sqlx::query_as(
        "select p.address, t.name from theorems t join projects p on p.id = t.project_id
         where t.slug = $1",
    )
    .bind(slug)
    .fetch_one(pool)
    .await
    .unwrap_or_else(|e| panic!("no theorem {slug}: {e}"));
    qed_core::address::theorem_path(&address, &name)
}
