//! qed-web: the site, the REST API, the MCP server, sitemaps, feeds and badges.
#![recursion_limit = "512"]

/// The version of this build, `YYYY.M.DHHMM+sha` from the commit (see build.rs).
pub const VERSION: &str = env!("QED_VERSION");

#[cfg(test)]
mod build_version;

mod accounts;
pub mod api;
pub mod assets;
mod auth;
mod auth_passkey;
mod collections;
pub mod config;
pub mod course;
pub mod identity;
pub mod mcp;
pub mod metrics;
mod native;
mod native_discovery;
pub mod net;
pub mod og;
pub mod openapi;
pub mod pages;
pub mod passkey;
pub mod pisa;
mod proof_graph;
pub mod ratelimit;
pub mod render;
pub mod responses;
pub mod schema_check;
pub mod seed;
pub mod seo;
pub mod shell;
pub mod state;
pub mod util;
mod workspace;

use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use tower::ServiceExt;
use tower_http::compression::CompressionLayer;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::trace::{DefaultMakeSpan, DefaultOnResponse, TraceLayer};

use crate::state::Shared;

/// The whole application.
pub fn app(st: Shared) -> Router {
    let api = Router::new()
        .route("/theorems", get(api::list_theorems))
        .route("/theorems/{project}/{*name}", get(api::get_theorem))
        .route("/verifications/{id}", get(api::get_verification))
        .route("/verifications/{id}/steps/{n}/log", get(api::get_step_log))
        .route("/verifications/{id}/files/{name}", get(api::get_file))
        .route("/log/head", get(api::log_head))
        .route("/log/entries", get(api::log_entries))
        .route("/log/entries/{seq}", get(api::log_entry))
        .route("/sources", get(api::list_sources))
        .route("/sources/{id}", get(api::get_source))
        .route("/projects", get(api::list_projects))
        .route("/projects/{slug}", get(api::get_project))
        .route("/fields", get(api::list_fields))
        .route("/suggest", get(api::suggest))
        .route("/submissions", post(api::post_submission))
        .route("/submissions/{id}", get(api::get_submission))
        .route("/check", post(api::post_check))
        .route(
            "/statements/find",
            get(api::get_find_statement).post(api::post_find_statement),
        )
        .route("/witness-runs", post(api::post_witness))
        .route("/status", get(api::status))
        .route("/native/projects/{project}/drafts", post(native::push))
        .route("/native/drafts/{id}", get(native::status))
        .route("/native/drafts/{id}/runs/{run}", get(native::run))
        .route("/native/drafts/{id}/publish", post(native::publish))
        .route("/native/search", get(native_discovery::get))
        .route("/native/releases/{id}", get(native::release))
        .route(
            "/native/releases/{id}/theorems/{*name}",
            get(proof_graph::get_api),
        )
        .route("/native/collections", post(collections::post_api))
        .route(
            "/native/collections/{account}/{slug}/{version}",
            get(collections::get_api),
        )
        .route_layer(middleware::from_fn(api::known_params))
        .fallback(api::not_found)
        .layer(middleware::from_fn_with_state(st.clone(), api::read_limits))
        .layer(
            CorsLayer::new()
                .allow_origin(AllowOrigin::any())
                .allow_methods([Method::GET, Method::HEAD, Method::OPTIONS])
                .expose_headers([
                    header::HeaderName::from_static("ratelimit-limit"),
                    header::HeaderName::from_static("ratelimit-remaining"),
                    header::HeaderName::from_static("ratelimit-reset"),
                ])
                .max_age(Duration::from_secs(86400)),
        );

    let workspace_router = Router::new()
        .route("/workspace", get(workspace::get))
        .route("/workspace/sign-in", post(workspace::sign_in))
        .route(
            "/workspace/password",
            get(workspace::password_page).post(accounts::login),
        )
        .route(
            "/workspace/register",
            get(accounts::register_page).post(accounts::register),
        )
        .route(
            "/workspace/recover",
            get(accounts::recover_page).post(accounts::recover),
        )
        .route("/workspace/account", get(accounts::settings))
        .route("/workspace/account/password", post(accounts::enroll))
        .route("/workspace/account/tokens", post(accounts::create_token))
        .route(
            "/workspace/account/recovery",
            post(accounts::replace_recovery),
        )
        .route(
            "/workspace/account/tokens/{id}/revoke",
            post(accounts::revoke_token),
        )
        .route("/workspace/sign-out", post(workspace::sign_out))
        .route(
            "/workspace/collections/new",
            get(collections::new_page).post(collections::post_form),
        )
        .route("/workspace/drafts", post(workspace::push))
        .route("/workspace/drafts/{id}", get(workspace::draft))
        .route("/workspace/drafts/{id}/publish", post(workspace::publish))
        .layer(middleware::from_fn(workspace::uncached));

    Router::new()
        .route("/", get(pages::home::get))
        .route("/index.md", get(pages::home::markdown_get))
        .route("/t/{project}/{*name}", get(pages::theorem::get))
        .route("/r/{id}", get(native::page))
        .route("/r/{id}/source.json", get(native::download))
        .route("/r/{id}/theorems/{*name}", get(proof_graph::page))
        .route("/c/{account}/{slug}/{version}", get(collections::page))
        .route("/p", get(pages::browse::projects))
        .route("/p/{slug}", get(pages::browse::project))
        .route("/p/{slug}/feed.xml", get(seo::project_feed))
        .route("/p/{slug}/b/{commit}", get(pages::browse::build))
        .route("/s", get(pages::browse::sources))
        .route("/s/{id}", get(pages::browse::source))
        .route("/f", get(pages::browse::fields_index))
        .route("/f/{*id}", get(pages::browse::field))
        .route("/search", get(pages::search::get))
        .route("/home", get(pages::feed::get))
        .route("/d", post(pages::discussion::start))
        .route(
            "/d/{id}",
            get(pages::discussion::get).post(pages::discussion::reply),
        )
        .route("/follows", post(pages::feed::post))
        .route("/auth", get(auth::get))
        .route("/settings", get(pages::settings::get))
        .route("/settings/name", post(pages::settings::name))
        .route(
            "/settings/passkeys/remove",
            post(pages::settings::remove_passkey),
        )
        .route(
            "/settings/sessions/end",
            post(pages::settings::end_other_sessions),
        )
        .route("/settings/tokens", post(pages::settings::create_token))
        .route(
            "/settings/tokens/{id}/revoke",
            post(pages::settings::revoke_token),
        )
        .route("/auth/me", get(auth::me))
        .route(
            "/auth/github",
            get(auth::github_go).post(auth::github_start),
        )
        .route("/auth/github/callback", get(auth::github_callback))
        .route("/auth/email", post(auth::email_start))
        .route("/auth/code", get(auth::code_get).post(auth::code_post))
        .route("/auth/new", get(auth::new_get).post(auth::new_post))
        .route("/auth/sign-out", post(auth::sign_out))
        .route("/auth/passkey/options", post(auth_passkey::options))
        .route("/auth/passkey/register", post(auth_passkey::register))
        .route("/auth/passkey/sign-in", post(auth_passkey::sign_in))
        .route("/learn", get(pages::learn::index))
        .route("/learn/{slug}", get(pages::learn::course))
        .route("/learn/{slug}/progress", get(pages::learn::progress))
        .route("/learn/{slug}/watched", post(pages::learn::watched))
        .route("/learn/{slug}/checks", post(pages::learn::submit))
        .route("/learn/{slug}/checks/{id}", get(pages::learn::check))
        .route("/learn/{slug}/quiz", post(pages::learn::quiz))
        .route(
            "/learn/{slug}/certificate",
            get(pages::certificates::claim_get).post(pages::certificates::claim_post),
        )
        .route("/learn/{slug}/{code}", get(pages::learn::episode))
        .route("/learn/{slug}/{code}/{rest}", get(pages::learn::task_link))
        .route(
            "/certificates/{id}",
            get(pages::certificates::page).post(pages::certificates::update),
        )
        .route("/og/learn/{file}", get(og::episode))
        .route("/explore", get(pages::explore::get))
        .route("/explore/searches", post(pages::explore::searched))
        .route("/v/{id}", get(pages::run::get))
        .route("/v/{id}/events", get(pages::run::events))
        .route(
            "/v/{id}/attestation.json",
            get(pages::run::attestation_json),
        )
        .route("/v/{id}/steps/{n}/log.txt", get(pages::run::step_log_txt))
        .route("/log", get(pages::log::index))
        .route("/log/key.pem", get(pages::log::key_pem))
        .route("/log/keys/{file}", get(pages::log::one_key_pem))
        .route("/log/{seq}", get(pages::log::entry))
        .route("/submit", get(pages::submit::get).post(pages::submit::post))
        .route("/submit/{id}", get(pages::submit::status))
        .route("/cli", get(pages::docs::cli))
        .route("/about", get(pages::docs::about))
        .route("/press", get(pages::press::get))
        .route("/api", get(pages::docs::api))
        .route("/data", get(pages::docs::data))
        .route("/data/theorems.jsonl", get(seo::export_theorems))
        .route("/data/log.jsonl", get(seo::export_log))
        .route("/witness", get(pages::docs::witness))
        .route("/status", get(pages::docs::status))
        .route("/{page}", get(root_file))
        .route("/mcp", any(mcp_dispatch))
        .route("/robots.txt", get(seo::robots))
        .route("/sitemap.xml", get(seo::sitemap_index))
        .route("/sitemaps/pages.xml", get(seo::sitemap_pages))
        .route("/sitemaps/{file}", get(seo::sitemap_theorems))
        .route("/feed.xml", get(seo::feed))
        .route("/llms.txt", get(seo::llms))
        .route("/opensearch.xml", get(seo::opensearch))
        .route("/site.webmanifest", get(seo::manifest))
        .route("/server.json", get(seo::server_json))
        .route(
            "/.well-known/mcp-registry-auth",
            get(seo::mcp_registry_auth),
        )
        .route("/favicon.ico", get(og::favicon_ico))
        .route("/og/site.png", get(og::site))
        .route("/og/t/{project}/{file}", get(og::theorem))
        .route("/og/p/{file}", get(og::project))
        .route("/badge/{project}/{*name}", get(badge))
        .route("/static/{*path}", get(static_file))
        .route("/healthz", get(healthz))
        .route("/api/openapi.json", get(api::openapi))
        .route("/api/v1/version", get(version))
        .route("/doi/{*doi}", get(pages::doi::resolve))
        .nest("/api/v1", api)
        .merge(workspace_router)
        .merge(if st.cfg.metrics_bind.is_none() {
            internal_routes()
        } else {
            Router::new()
        })
        .fallback(fallback)
        .route_layer(middleware::from_fn_with_state(st.clone(), metrics::record))
        .layer(middleware::from_fn(security_headers))
        .layer(CompressionLayer::new())
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(DefaultMakeSpan::new().level(tracing::Level::INFO))
                .on_response(DefaultOnResponse::new().level(tracing::Level::INFO)),
        )
        .layer(middleware::from_fn_with_state(st.clone(), canonical_host))
        .with_state(st)
}

/// `/metrics` and the hooks under `/internal/`. With `QED_METRICS` set they are served only on that
/// listener ([`internal_app`]), which the ingress does not route.
fn internal_routes() -> Router<Shared> {
    Router::new()
        .route("/internal/indexnow", post(seo::indexnow_hook))
        .route("/metrics", get(metrics::metrics))
}

/// The application on the `QED_METRICS` listener.
pub fn internal_app(st: Shared) -> Router {
    internal_routes()
        .route("/healthz", get(healthz))
        .with_state(st)
}

/// `GET /api/v1/version`: what this binary was built from and the images the deployment runs
/// (docs/deployment.md). The production check compares `commit` with main's latest release.
async fn version() -> Response {
    let images: std::collections::BTreeMap<String, String> = [
        ("web", "QED_IMAGE_WEB"),
        ("worker", "QED_IMAGE_WORKER"),
        ("verify", "QED_IMAGE_VERIFY"),
    ]
    .into_iter()
    .filter_map(|(role, var)| {
        std::env::var(var)
            .ok()
            .filter(|v| !v.is_empty())
            .map(|image| (role.to_string(), image))
    })
    .collect();
    let mut r = axum::Json(qed_core::build::BuildInfo::current().document(&images)).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// Pages at the root with one segment that are not routes of their own: markdown copies of the
/// docs pages (`/about.md`), app icons (`/icon-192.png`) and the IndexNow key file (`/{key}.txt`).
async fn root_file(
    State(st): State<Shared>,
    Path(page): Path<String>,
    Query(q): Query<pages::profile::ProfileQuery>,
    headers: HeaderMap,
) -> Response {
    if let Some(handle) = page.strip_prefix('@') {
        return pages::profile::get(st, handle, q, &headers).await;
    }
    if page.ends_with(".md") {
        return pages::docs::page_markdown(State(st), Path(page)).await;
    }
    if page.starts_with("icon-") && page.ends_with(".png") {
        return og::icon(State(st), Path(page)).await;
    }
    if page.ends_with(".txt") {
        return seo::indexnow_key(State(st), Path(page)).await;
    }
    fallback(
        State(st),
        Uri::try_from(format!("/{page}")).unwrap_or_default(),
    )
    .await
}

/// `/mcp`: browsers asking for HTML get the docs page; MCP clients get the server.
async fn mcp_dispatch(State(st): State<Shared>, mut req: Request) -> Response {
    if let Some(value) = req.headers_mut().get_mut(header::AUTHORIZATION) {
        value.set_sensitive(true);
    }
    let wants_html = req.method() == Method::GET
        && req
            .headers()
            .get(header::ACCEPT)
            .and_then(|a| a.to_str().ok())
            .map(|a| a.contains("text/html") && !a.contains("text/event-stream"))
            .unwrap_or(false);
    if wants_html {
        return pages::docs::mcp_page(&st).await;
    }
    let peer = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| c.0);
    let ip = net::client_ip(req.headers(), peer, st.cfg.trust_proxy);
    let d = st.limiter.hit(ratelimit::MCP, &ip);
    if !d.allowed {
        return api::ApiError::limited(&d, "MCP requests a minute").into_response();
    }
    let svc = mcp::service(st.clone());
    let Ok(mut r) = svc.oneshot(req).await;
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r.map(Body::new).into_response()
}

async fn healthz(State(st): State<Shared>) -> Response {
    match sqlx::query_scalar::<_, i32>("select 1")
        .fetch_one(&st.db)
        .await
    {
        Ok(_) => (StatusCode::OK, "ok").into_response(),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "database unavailable").into_response(),
    }
}

async fn badge(
    State(st): State<Shared>,
    Path((project, name)): Path<(String, String)>,
) -> Response {
    let name = name.strip_suffix(".svg").unwrap_or(&name).to_string();
    let (status, polarity) =
        match qed_core::read::theorems::detail(&st.db, &format!("{project}/{name}")).await {
            Ok(Some(t)) => (t.status, t.polarity),
            Ok(None) => ("unknown".into(), None),
            Err(_) => {
                return (StatusCode::SERVICE_UNAVAILABLE, "database unavailable").into_response();
            }
        };
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
            (header::HeaderName::from_static("x-robots-tag"), "noindex"),
        ],
        render::badge_svg(&status, polarity.as_deref()),
    )
        .into_response()
}

async fn static_file(State(st): State<Shared>, Path(path): Path<String>) -> Response {
    match st.assets.get(&path) {
        Some((a, hashed)) => {
            let cache = if hashed {
                "public, max-age=31536000, immutable"
            } else {
                "public, max-age=300"
            };
            let mut r = (StatusCode::OK, a.bytes.clone()).into_response();
            if let Ok(v) = HeaderValue::from_str(&a.mime) {
                r.headers_mut().insert(header::CONTENT_TYPE, v);
            }
            r.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
            if path.starts_with("fonts/") {
                r.headers_mut().insert(
                    header::ACCESS_CONTROL_ALLOW_ORIGIN,
                    HeaderValue::from_static("*"),
                );
            }
            r
        }
        None => (StatusCode::NOT_FOUND, "no such file").into_response(),
    }
}

async fn fallback(State(st): State<Shared>, uri: Uri) -> Response {
    pages::PageError::not_found(
        "There is no page at this address",
        "Check the address for a typing mistake, or start from search.",
    )
    .render(&st, uri.path())
}

/// Aliases preserve the method and raw path/query when moving to the canonical origin.
/// Legacy clients keep their credentials on qed.so instead of following a cross-host redirect.
async fn canonical_host(State(st): State<Shared>, req: Request, next: Next) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(|h| h.split(':').next().unwrap_or(h).to_ascii_lowercase());
    if let Some(h) = host
        && h != st.cfg.host
        // During preparation the new home already serves HTTPS while the old origin is live.
        // A cached permanent redirect back to qed.so would loop after the cutover.
        && !(h == "qedsquare.com" && st.cfg.host == "qed.so")
        && st.cfg.redirect_hosts.iter().any(|r| r == &h)
    {
        let path = req.uri().path();
        if h == "qed.so"
            && st.cfg.host == "qedsquare.com"
            && (path == "/api"
                || path.starts_with("/api/")
                || path == "/mcp"
                || path == "/.well-known/mcp-registry-auth")
        {
            return next.run(req).await;
        }
        let pq = req
            .uri()
            .path_and_query()
            .map(|p| p.as_str())
            .unwrap_or("/");
        let to = format!("{}{pq}", st.cfg.origin);
        let mut r = StatusCode::PERMANENT_REDIRECT.into_response();
        if let Ok(v) = HeaderValue::from_str(&to) {
            r.headers_mut().insert(header::LOCATION, v);
        }
        r.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=86400"),
        );
        return r;
    }
    next.run(req).await
}

async fn security_headers(req: Request, next: Next) -> Response {
    let is_mcp = req.uri().path() == "/mcp";
    // Episodes play their video from YouTube's privacy-enhanced domain, and nothing else frames.
    let frames = req.uri().path().starts_with("/learn/");
    let mut r = next.run(req).await;
    let h = r.headers_mut();
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        "referrer-policy",
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    h.insert(
        "permissions-policy",
        HeaderValue::from_static("camera=(), microphone=(), geolocation=(), interest-cohort=()"),
    );
    if !is_mcp {
        h.insert(
            "content-security-policy",
            HeaderValue::from_static(if frames {
                "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; frame-src https://www.youtube-nocookie.com; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
            } else {
                "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
            }),
        );
    }
    h.insert(
        "strict-transport-security",
        HeaderValue::from_static("max-age=63072000; includeSubDomains"),
    );
    r
}

#[cfg(test)]
mod canonical_host_tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn legacy_client_requests_keep_their_method_authorization_and_body() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://nobody@127.0.0.1:9/none")
            .expect("a lazy pool");
        let mut cfg = config::Config::for_tests("unused");
        cfg.origin = "https://qedsquare.com".into();
        cfg.host = "qedsquare.com".into();
        cfg.redirect_hosts.push("qed.so".into());
        let st = Arc::new(state::AppState::new(pool, cfg, pisa::from_config(None)));
        let router = Router::new()
            .fallback(any(|request: Request| async {
                let method = request.method().clone();
                let authorization = request.headers()[header::AUTHORIZATION].clone();
                let body = axum::body::to_bytes(request.into_body(), 1024)
                    .await
                    .expect("body");
                (
                    [(header::AUTHORIZATION, authorization)],
                    format!("{method}:{}", String::from_utf8_lossy(&body)),
                )
            }))
            .layer(middleware::from_fn_with_state(st, canonical_host));
        for path in [
            "/api",
            "/api/v1/native/projects/test/drafts",
            "/mcp",
            "/.well-known/mcp-registry-auth",
        ] {
            let request = Request::builder()
                .method("POST")
                .uri(path)
                .header(header::HOST, "QED.SO:443")
                .header(header::AUTHORIZATION, "Bearer retained-token")
                .body(Body::from("{\"proof\":\"True\"}"))
                .expect("request");
            let response = router.clone().oneshot(request).await.expect("response");
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(
                response.headers()[header::AUTHORIZATION],
                "Bearer retained-token"
            );
            let body = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .expect("body");
            assert_eq!(&body[..], b"POST:{\"proof\":\"True\"}");
        }
        let request = Request::builder()
            .uri("/apiary")
            .header(header::HOST, "qed.so")
            .body(Body::empty())
            .expect("request");
        let response = router.oneshot(request).await.expect("response");
        assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
    }
}
