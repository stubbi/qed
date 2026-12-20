//! qed-web: the site, the REST API, the MCP server, sitemaps, feeds and badges.
#![recursion_limit = "512"]

/// The version of this build, `YYYY.M.DHHMM+sha` from the commit (see build.rs).
pub const VERSION: &str = env!("QED_VERSION");

#[cfg(test)]
mod build_version;
pub mod checks;

pub mod account_limits;
pub mod api;
pub mod assets;
mod auth;
mod auth_passkey;
pub mod avatar;
pub mod config;
pub mod course;
pub mod downloads;
mod filters;
pub mod identity;
// Lean's first error explained; the check in the browser explains its own with it.
use qed_learn::lean_messages;
pub mod library;
pub mod live;
pub mod mcp;
pub mod metrics;
pub mod modules;
mod native;
mod native_discovery;
pub mod net;
pub mod og;
pub mod openapi;
pub mod packages;
pub mod pages;
pub mod passkey;
mod proof_graph;
pub mod pulls;
pub mod ratelimit;
pub mod render;
pub mod responses;
pub mod schema_check;
pub mod seed;
pub mod send_timeout;
pub mod seo;
pub mod shell;
pub mod state;
pub mod util;
mod verification_batches;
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
use tower_http::compression::predicate::{DefaultPredicate, NotForContentType, Predicate};
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::trace::{DefaultMakeSpan, DefaultOnResponse, TraceLayer};

use crate::state::Shared;

/// The whole application.
pub fn app(st: Shared) -> Router {
    let api = Router::new()
        .route("/theorems", get(api::list_theorems))
        .route("/theorems/by-path/{*path}", get(api::get_theorem_by_path))
        .route("/theorems/{project}/{*name}", get(api::get_theorem))
        .route("/verifications/{id}", get(api::get_verification))
        .route("/verifications/{id}/steps/{n}/log", get(api::get_step_log))
        .route("/verifications/{id}/files/{name}", get(api::get_file))
        .route("/log/head", get(api::log_head))
        .route("/log/entries", get(api::log_entries))
        .route("/log/entries/{seq}", get(api::log_entry))
        .route("/fields", get(api::list_fields))
        .route("/toolchains", get(api::list_toolchains))
        .route("/suggest", get(api::suggest))
        .route("/accounts/{handle}", get(api::get_account))
        .route("/account/profile", axum::routing::put(api::put_profile))
        .route("/account/limits", get(account_limits::get))
        .route("/feed", get(api::get_feed))
        .route(
            "/statements/find",
            get(api::get_find_statement).post(api::post_find_statement),
        )
        .route("/modules/find", post(modules::find))
        .route("/modules/{key}", get(modules::get))
        .route("/modules/{key}/compiled", get(modules::compiled))
        .route("/packages/resolve", get(packages::resolve))
        .route(
            "/packages/{manifest}/{transport}/objects/{kind}",
            get(packages::object),
        )
        .route(
            "/packages/{manifest}/{transport}/lake/revisions/{scope}/{file}",
            get(packages::revision),
        )
        .route(
            "/packages/{manifest}/{transport}/lake/artifacts/{scope}/{file}",
            get(packages::archive),
        )
        .route("/witness-runs", post(api::post_witness))
        .route("/status", get(api::status))
        .route(
            "/verification-batches",
            post(verification_batches::post).layer(axum::extract::DefaultBodyLimit::max(
                qed_source::verification::MAX_BODY_BYTES,
            )),
        )
        .route("/verification-batches/{id}", get(verification_batches::get))
        .route(
            "/verification-batches/{id}/publish",
            post(verification_batches::publish),
        )
        .route(
            "/verification-batches/{id}/withdraw",
            post(verification_batches::withdraw),
        )
        .route(
            "/verification-batches/{id}/items/{item}/verification",
            get(verification_batches::evidence),
        )
        .route(
            "/exports/{sha256}",
            get(checks::get_export).put(checks::put_export),
        )
        .route(
            "/checks",
            get(checks::list)
                .post(checks::post)
                .layer(axum::extract::DefaultBodyLimit::max(
                    checks::MAX_REQUEST_BYTES,
                )),
        )
        .route("/checks/{id}", get(checks::get))
        .route("/checks/{id}/verification", get(checks::verification))
        .route("/checks/{id}/events", get(checks::events))
        .route("/native/projects/{project}/drafts", post(native::push))
        .route("/native/drafts/{id}", get(native::status))
        .route("/native/drafts/{id}/events", get(native::events))
        .route("/native/drafts/{id}/runs/{run}", get(native::run))
        .route("/native/drafts/{id}/publish", post(native::publish))
        .route("/native/search", get(native_discovery::get))
        .route("/native/releases/{id}", get(native::release))
        .route(
            "/native/releases/{id}/theorems/{*name}",
            get(proof_graph::get_api),
        )
        .route_layer(middleware::from_fn(api::known_params))
        .fallback(api::not_found)
        // A nested router's fallback is tried only when no route of the site matches, and the
        // site's `/{page}/{*rest}` matches every deeper path. As a route, after `route_layer`
        // as the fallback is, an unknown endpoint keeps its JSON error.
        .route("/{*rest}", any(api::not_found))
        .layer(middleware::from_fn_with_state(st.clone(), api::read_limits))
        .layer(
            CorsLayer::new()
                .allow_origin(AllowOrigin::any())
                .allow_methods([Method::GET, Method::HEAD, Method::OPTIONS])
                .expose_headers([
                    header::HeaderName::from_static("ratelimit-limit"),
                    header::HeaderName::from_static("ratelimit-remaining"),
                    header::HeaderName::from_static("ratelimit-reset"),
                    header::HeaderName::from_static("x-qed-sha256"),
                    header::ETAG,
                ])
                .max_age(Duration::from_secs(86400)),
        );

    let workspace_router = Router::new()
        .route("/workspace", get(workspace::get))
        .route("/workspace/drafts", post(workspace::push))
        .route("/workspace/drafts/{id}", get(workspace::draft))
        .route("/workspace/drafts/{id}/publish", post(workspace::publish))
        .layer(middleware::from_fn(workspace::uncached));

    Router::new()
        .route("/", get(pages::home::get))
        .route("/index.md", get(pages::home::markdown_get))
        .route("/t/{project}/{*name}", get(pages::theorem::moved_from_slug))
        .route("/r/{id}", get(native::moved))
        .route("/r/{id}/source.json", get(native::download))
        .route("/r/{id}/theorems/{*name}", get(proof_graph::moved))
        .route("/f", get(|| async { moved("/explore") }))
        .route(
            "/f/{*id}",
            get(|Path(id): Path<String>| async move {
                moved(&format!("/explore?field={}", util::q(&id)))
            }),
        )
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
        .route("/settings/profile", post(pages::settings::profile))
        .route("/settings/handle", post(pages::settings::handle))
        .route(
            "/settings/avatar",
            post(pages::settings::avatar).layer(axum::extract::DefaultBodyLimit::max(
                avatar::MAX_BYTES + 64 * 1024,
            )),
        )
        .route(
            "/settings/avatar/remove",
            post(pages::settings::remove_avatar),
        )
        .route(
            "/settings/pins",
            get(pages::settings::pins_get).post(pages::settings::pins_post),
        )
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
        .route(
            "/learn/{slug}/checks/{id}/events",
            get(pages::learn::check_events),
        )
        .route("/learn/{slug}/quiz", post(pages::learn::quiz))
        .route("/learn/{slug}/answers", post(pages::learn::answers))
        .route("/learn/{slug}/findings", post(pages::learn::findings))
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
        .route("/runs/{id}", get(pages::run::get))
        .route("/runs/{id}/events", get(pages::run::events))
        .route(
            "/runs/{id}/attestation.json",
            get(pages::run::attestation_json),
        )
        .route(
            "/runs/{id}/steps/{n}/log.txt",
            get(pages::run::step_log_txt),
        )
        .route("/v/{id}", get(pages::run::moved))
        .route("/v/{id}/{*rest}", get(pages::run::moved))
        .route("/log/key.pem", get(pages::keys::key_pem))
        .route("/log/keys/{file}", get(pages::keys::one_key_pem))
        .route("/connect", get(pages::docs::connect))
        .route("/cli", get(|| async { moved("/connect#cli") }))
        .route("/about", get(pages::docs::about))
        .route("/press", get(pages::press::get))
        .route("/toolchains", get(pages::toolchains::get))
        .route("/api", get(|| async { moved("/connect#api") }))
        .route("/data", get(|| async { moved("/connect#data") }))
        .route("/data/theorems.jsonl", get(seo::export_theorems))
        .route("/data/log.jsonl", get(seo::export_log))
        .route("/witness", get(|| async { moved("/connect#witness") }))
        .route("/{page}", get(root_file))
        .route("/{page}/{*rest}", get(under_page))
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
        .route("/.well-known/security.txt", get(seo::security_txt))
        .route("/favicon.ico", get(og::favicon_ico))
        .route("/og/site.png", get(og::site))
        .route("/og/t/{project}/{file}", get(og::theorem))
        .route("/og/{*path}", get(og::theorem_at))
        .route("/badge/{*path}", get(badge))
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
        // Compiled modules (application/octet-stream) go out as stored, streamed and checked.
        .layer(CompressionLayer::new().compress_when(
            DefaultPredicate::new().and(NotForContentType::const_new("application/octet-stream")),
        ))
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
    // `?tab=` picks a page under the profile; an unknown tab is the overview, as on GitHub. The
    // Markdown copy is the overview's alone, so `.md` ignores the tab.
    let sub = q
        .tab
        .as_deref()
        .filter(|_| !page.ends_with(".md"))
        .and_then(pages::profile::Sub::tab)
        .unwrap_or(pages::profile::Sub::Overview);
    if let Some(handle) = page.strip_prefix('@') {
        // `/@name` was the address of every profile. A name of a QED page keeps it.
        let name = handle.strip_suffix(".md").unwrap_or(handle);
        if !qed_core::read::owners::valid_login(name) || qed_core::names::is_reserved(name) {
            return pages::profile::get(st, handle, false, sub, q, &headers).await;
        }
        let mut at = qed_core::read::owners::page(name);
        if name.len() != handle.len() {
            at.push_str(".md");
        }
        let mut to = sub.path(&at);
        if let Some(after) = &q.after {
            to = util::with_query(&to, "after", after);
        }
        return moved(&to);
    }
    let handle = page.strip_suffix(".md").unwrap_or(&page);
    if qed_core::read::owners::valid_login(handle) && !qed_core::names::is_reserved(handle) {
        return pages::profile::get(st, &page, true, sub, q, &headers).await;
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

/// `/{page}/{*rest}`: everything under a first segment that is not a route of its own. In order:
/// a profile's pictures and files (`avatar/{file}`, `cite.bib`, `cite.json`, `feed.xml`), then the
/// project, theorem or run list the path names (`qed_core::read::resolve`), then a QED project's
/// published release or a theorem in it (`native::at_path`), then the old addresses
/// of profile tabs, which moved to `?tab=`. Routes of the site's own pages, such as
/// `/learn/{slug}`, have a fixed first segment and win over this one.
async fn under_page(
    State(st): State<Shared>,
    uri: Uri,
    Query(q): Query<pages::profile::ProfileQuery>,
    headers: HeaderMap,
) -> Response {
    let Some(segments) = util::segments(uri.path()) else {
        return fallback(State(st), uri).await;
    };
    let (page, rest) = match segments.split_first() {
        Some((page, rest)) => (page.clone(), rest),
        None => return fallback(State(st), uri).await,
    };
    match rest {
        [a, file] if a == "avatar" => {
            return avatar::serve(State(st), Path((page, file.clone()))).await;
        }
        [file] => {
            if let Some(sub) = pages::profile::Sub::file(file) {
                return profile_file(st, &uri, &page, sub, q, &headers).await;
            }
        }
        _ => {}
    }
    let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
    match qed_core::read::resolve::resolve(&st.db, &parts).await {
        Ok(Some(found)) => return resolved(st, &uri, &parts, found, &headers).await,
        Ok(None) => {}
        Err(e) => return pages::PageError::Db(e).render(&st, uri.path()),
    }
    if let Some(page) = native::at_path(&st, &uri, &parts, &headers).await {
        return page;
    }
    if let [tab] = rest
        && let Some(sub) = pages::profile::Sub::tab(tab)
        && let Some(to) = moved_tab(&page, sub, &q)
    {
        return to;
    }
    fallback(State(st), uri).await
}

/// The page a resolved path names. A path whose owner or repository is spelled in another case
/// moves to the stored spelling first.
async fn resolved(
    st: Shared,
    uri: &Uri,
    parts: &[&str],
    found: qed_core::read::resolve::Resolved,
    headers: &HeaderMap,
) -> Response {
    use qed_core::read::resolve::Resolved;
    let address = match &found {
        Resolved::Project { address, .. }
        | Resolved::Theorem { address, .. }
        | Resolved::ProjectRuns { address, .. } => address,
    };
    // `resolve` matches an address of `depth` segments against the first `depth` path segments
    // (an encoded `/` never joins two), so the project's part of the path is `parts[..depth]`.
    let depth = address.split('/').count();
    let (Some(first), Some(others)) = (parts.first(), parts.get(1..depth)) else {
        return fallback(State(st), uri.clone()).await;
    };
    let given = qed_core::address::address_of_path(first)
        .map(|owner| std::iter::once(owner).chain(others.iter().copied()))
        .map(|p| p.collect::<Vec<_>>().join("/"));
    if given.as_deref() != Some(address.as_str()) {
        // The rest of the path as it came, after the project's segments.
        let tail: String = uri
            .path()
            .split('/')
            .skip(1 + depth)
            .map(|s| format!("/{s}"))
            .collect();
        let mut to = format!("{}{tail}", qed_core::address::project_path(address));
        if let Some(query) = uri.query() {
            to.push('?');
            to.push_str(query);
        }
        return moved(&to);
    }
    match found {
        Resolved::Theorem {
            project_id,
            address,
            name,
        } => {
            pages::theorem::at_address(&st, project_id, &address, &name, headers, uri.query()).await
        }
        Resolved::Project { id, address } => {
            let q = Query::<pages::project::PageQuery>::try_from_uri(uri)
                .map(|q| q.0)
                .unwrap_or_default();
            pages::project::get(&st, id, &address, &q).await
        }
        Resolved::ProjectRuns { id, address } => {
            let q = Query::<pages::project::PageQuery>::try_from_uri(uri)
                .map(|q| q.0)
                .unwrap_or_default();
            pages::project::runs(&st, id, &address, &q).await
        }
    }
}

/// `/{name}/cite.bib`, `/{name}/cite.json` and `/{name}/feed.xml`.
async fn profile_file(
    st: Shared,
    uri: &Uri,
    page: &str,
    sub: pages::profile::Sub,
    q: pages::profile::ProfileQuery,
    headers: &HeaderMap,
) -> Response {
    if let Some(name) = page.strip_prefix('@') {
        // `/@name/...` is kept only by a name of a QED page, as `/@name` is.
        if !qed_core::read::owners::valid_login(name) || qed_core::names::is_reserved(name) {
            return pages::profile::get(st, name, false, sub, q, headers).await;
        }
        return moved(&with_after(
            &sub.path(&qed_core::read::owners::page(name)),
            &q,
        ));
    }
    if qed_core::read::owners::valid_login(page) && !qed_core::names::is_reserved(page) {
        return pages::profile::get(st, page, true, sub, q, headers).await;
    }
    fallback(State(st), uri.clone()).await
}

/// Where the old address `/{page}/{tab}` of a profile tab moved: `/{page}?tab={tab}`. `None`
/// when `page` cannot be a profile.
fn moved_tab(
    page: &str,
    sub: pages::profile::Sub,
    q: &pages::profile::ProfileQuery,
) -> Option<Response> {
    use qed_core::{names::is_reserved, read::owners};
    let at = match page.strip_prefix('@') {
        // `/@name` is kept only by a name of a QED page, as in `root_file`.
        Some(name) if !owners::valid_login(name) || is_reserved(name) => {
            format!("/@{}", util::seg(name))
        }
        Some(name) => owners::page(name),
        None if owners::valid_login(page) && !is_reserved(page) => format!("/{}", util::seg(page)),
        None => return None,
    };
    Some(moved(&with_after(&sub.path(&at), q)))
}

/// `path` with the request's `after` cursor, if it had one.
fn with_after(path: &str, q: &pages::profile::ProfileQuery) -> String {
    match &q.after {
        Some(after) => util::with_query(path, "after", after),
        None => path.to_string(),
    }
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
        return moved("/connect#mcp");
    }
    let peer = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| c.0);
    let ip = net::client_ip(req.headers(), peer, st.cfg.trust_proxy);
    if let Err(limited) = account_limits::mcp(&st, Some(req.headers()), &ip).await {
        return limited.into_response();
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

/// `/badge/{address}/{name}.svg`, the badge of the theorem at `/{address}/{name}`, and its old
/// address `/badge/{project}/{name}.svg`.
async fn badge(State(st): State<Shared>, uri: Uri) -> Response {
    let path = uri.path().strip_prefix("/badge").unwrap_or_default();
    let path = path.strip_suffix(".svg").unwrap_or(path);
    let mut found = pages::theorem::at_path(&st, path).await;
    if let Ok(None) = found
        && let Some((project, name)) = path.trim_start_matches('/').split_once('/')
        && let (Some(project), Some(name)) = (util::decode(project), util::decode(name))
    {
        let slug = format!("{project}/{name}");
        found = qed_core::read::theorems::detail(&st.db, &slug).await;
    }
    let (status, polarity) = match found {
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

/// A page that moved for good: browsers and crawlers follow it and keep the method.
pub(crate) fn moved(to: &str) -> Response {
    let mut r = StatusCode::PERMANENT_REDIRECT.into_response();
    if let Ok(v) = HeaderValue::from_str(to) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    r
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
        let st = Arc::new(state::AppState::new(pool, cfg));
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
