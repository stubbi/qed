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
    pub async fn get(&self, uri: &str) -> Resp {
        self.req("GET", uri, &[("accept", "text/html")], None).await
    }
}

/// A repository host that answers every `lean-toolchain` read with `0`.
pub struct FakeRepoFiles(pub qed_web::toolchain::Toolchain);

#[async_trait::async_trait]
impl qed_web::toolchain::RepoFiles for FakeRepoFiles {
    async fn lean_toolchain(&self, _repo: &str, _commit: &str) -> qed_web::toolchain::Toolchain {
        self.0.clone()
    }
}

/// The toolchain the fake host answers by default; the seed has an environment for it.
pub const TOOLCHAIN: &str = "leanprover/lean4:v4.36.0";

/// The site on a freshly seeded database, with a repository host that answers [`TOOLCHAIN`].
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

/// The app on a database [`seed`] already seeded, with a repository host that answers
/// [`TOOLCHAIN`], and its state changed by `f`.
pub async fn app_seeded(pool: &PgPool, f: impl FnOnce(&mut AppState)) -> App {
    let names: Vec<(String, String)> =
        sqlx::query_as("select name, '' from theorems where status in ('verified','conditional')")
            .fetch_all(pool)
            .await
            .expect("names");
    let mut st = AppState::new(
        pool.clone(),
        Config::for_tests("unused"),
        Arc::new(fake_pisa::FakePisa::new(names)),
    );
    st.repo_files = Arc::new(FakeRepoFiles(qed_web::toolchain::Toolchain::Named(
        TOOLCHAIN.into(),
    )));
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

// The fake PISA that only tests may use; it names these types as `super::…`.
#[allow(unused_imports)]
pub use qed_web::pisa::{CheckRequest, Pisa, PisaError, PisaHealth, SearchHit};
#[path = "../../src/fake_pisa.rs"]
pub mod fake_pisa;

/// HTML text back to plain text: named entities and numeric ones such as `&#38;`.
pub fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(end) = tail.find(';') else {
            out.push_str(tail);
            return out;
        };
        let entity = &tail[1..end];
        let ch = match entity {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            e if e.starts_with("#x") => u32::from_str_radix(&e[2..], 16)
                .ok()
                .and_then(char::from_u32),
            e if e.starts_with('#') => e[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &tail[end + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}
