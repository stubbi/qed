//! The REST API, `/api/v1`. JSON in and out; every error is
//! `{"error": {"code", "message", "next"}}` with a status that matches the code.

use axum::Json;
use axum::extract::{MatchedPath, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use qed_core::read::{
    self, fields, kernels, log as qlog, registry, runs, search, stats, submissions, theorems,
    verifications,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::net::{Peer, client_ip};
use crate::pages::run::head_valid;
use crate::pisa::CheckRequest;
use crate::ratelimit::{self, Decision};
use crate::state::{AppState, Shared};
use crate::submit::{self, Invalid, Via};
use crate::util;

/// An API error.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub next: String,
    pub fields: Vec<Invalid>,
    /// Hints that only some errors carry, boxed to keep the error small.
    pub hints: Option<Box<Hints>>,
}

/// What to do next over MCP, when it differs from `next`, and up to three things the caller may
/// have meant: names, slugs or parameters.
#[derive(Debug, Default)]
pub struct Hints {
    pub next_mcp: Option<String>,
    pub did_you_mean: Vec<Value>,
    /// Response headers, such as the rate limit or `Retry-After`.
    pub headers: Vec<(&'static str, String)>,
}

impl ApiError {
    pub fn new(
        status: StatusCode,
        code: &'static str,
        message: impl Into<String>,
        next: impl Into<String>,
    ) -> ApiError {
        ApiError {
            status,
            code,
            message: message.into(),
            next: next.into(),
            fields: vec![],
            hints: None,
        }
    }
    /// The next step for an agent on MCP: which tool to call.
    pub fn mcp(mut self, next: impl Into<String>) -> ApiError {
        self.hints.get_or_insert_default().next_mcp = Some(next.into());
        self
    }
    pub fn suggest(mut self, items: Vec<Value>) -> ApiError {
        self.hints.get_or_insert_default().did_you_mean = items.into_iter().take(3).collect();
        self
    }
    pub fn header(&mut self, name: &'static str, value: String) {
        self.hints
            .get_or_insert_default()
            .headers
            .push((name, value));
    }
    pub fn next_mcp(&self) -> Option<&str> {
        self.hints.as_ref().and_then(|h| h.next_mcp.as_deref())
    }
    pub fn did_you_mean(&self) -> &[Value] {
        self.hints
            .as_ref()
            .map(|h| h.did_you_mean.as_slice())
            .unwrap_or(&[])
    }
    pub fn not_found(message: impl Into<String>, next: impl Into<String>) -> ApiError {
        ApiError::new(StatusCode::NOT_FOUND, "not_found", message, next)
    }
    pub fn bad_request(message: impl Into<String>, next: impl Into<String>) -> ApiError {
        ApiError::new(StatusCode::BAD_REQUEST, "bad_request", message, next)
    }
    pub fn invalid(fields: Vec<Invalid>) -> ApiError {
        let message = fields
            .iter()
            .map(|f| f.message.clone())
            .collect::<Vec<_>>()
            .join(" ");
        let next = fields
            .iter()
            .map(|f| f.next.clone())
            .collect::<Vec<_>>()
            .join(" ");
        // A host that did not answer is no fault of the request: try again.
        let unreachable = fields.iter().any(|f| f.code == "unreachable");
        ApiError {
            status: if unreachable {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                StatusCode::UNPROCESSABLE_ENTITY
            },
            code: if unreachable {
                "unavailable"
            } else {
                "invalid"
            },
            message,
            next,
            fields,
            hints: None,
        }
    }
    pub fn limited(d: &Decision, what: &str) -> ApiError {
        let mut e = ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            format!(
                "This address has used its {} {what} for this window.",
                d.limit
            ),
            format!(
                "Wait {} seconds, then send the request again.",
                d.reset.max(1)
            ),
        );
        e.hints.get_or_insert_default().headers = d.headers();
        e
    }
    pub fn unavailable(message: impl Into<String>, next: impl Into<String>) -> ApiError {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            message,
            next,
        )
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        tracing::error!(error = %e, "database error in the API");
        let mut a = ApiError::unavailable(
            "The registry database did not answer.",
            "Send the request again in a minute. GET /api/v1/status says whether the database is up.",
        );
        a.header("retry-after", "60".into());
        a
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body =
            json!({"error": {"code": self.code, "message": self.message, "next": self.next}});
        if !self.fields.is_empty() {
            body["error"]["fields"] = json!(self.fields.iter().map(|f| json!({"field": f.field, "code": f.code, "message": f.message, "next": f.next})).collect::<Vec<_>>());
        }
        if !self.did_you_mean().is_empty() {
            body["error"]["did_you_mean"] = json!(self.did_you_mean());
        }
        let mut resp = (self.status, Json(body)).into_response();
        for (k, v) in self.hints.map(|h| h.headers).unwrap_or_default() {
            if let Ok(v) = HeaderValue::from_str(&v) {
                resp.headers_mut().insert(k, v);
            }
        }
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        resp
    }
}

type ApiResult = Result<Response, ApiError>;

fn ok(v: Value) -> ApiResult {
    let mut r = Json(v).into_response();
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=30"),
    );
    Ok(r)
}

/// Count reads against the read limit and add the rate-limit headers to every API response.
pub async fn read_limits(
    State(st): State<Shared>,
    Peer(peer): Peer,
    req: Request,
    next: Next,
) -> Response {
    let ip = client_ip(req.headers(), peer, st.cfg.trust_proxy);
    if req.method() == Method::GET || req.method() == Method::HEAD {
        let d = st.limiter.hit(ratelimit::READ, &ip);
        if !d.allowed {
            return ApiError::limited(&d, "reads a minute").into_response();
        }
        let mut resp = next.run(req).await;
        for (k, v) in d.headers() {
            if let Ok(v) = HeaderValue::from_str(&v) {
                resp.headers_mut().insert(k, v);
            }
        }
        return resp;
    }
    next.run(req).await
}

/// The query parameters each endpoint takes. Any other parameter is refused, so that a typo such
/// as `since=` does not silently return everything.
const PARAMS: &[(&str, &[&str])] = &[
    ("/theorems", LIST_PARAMS),
    (
        "/statements/find",
        &["statement", "type_sha256", "statement_sha256", "limit"],
    ),
    ("/log/entries", &["after", "limit"]),
];

/// Refuse query parameters an endpoint does not take, naming the ones it does.
pub async fn known_params(path: MatchedPath, req: Request, next: Next) -> Response {
    let route = path.as_str().trim_start_matches("/api/v1");
    let allowed: &[&str] = PARAMS
        .iter()
        .find(|(p, _)| *p == route)
        .map(|(_, a)| *a)
        .unwrap_or(&[]);
    if let Some(query) = req.uri().query() {
        for (k, _) in url::form_urlencoded::parse(query.as_bytes()) {
            if !allowed.contains(&k.as_ref()) {
                let next_step = if allowed.is_empty() {
                    format!("{} takes no query parameters.", path.as_str())
                } else {
                    format!("{} takes: {}.", path.as_str(), allowed.join(", "))
                };
                let near: Vec<Value> = allowed
                    .iter()
                    .filter(|a| a.contains(k.as_ref()) || k.contains(*a))
                    .map(|a| Value::String(a.to_string()))
                    .collect();
                return ApiError::bad_request(format!("Unknown parameter {k}."), next_step)
                    .suggest(near)
                    .into_response();
            }
        }
    }
    next.run(req).await
}

/// `Query` whose errors are the API's JSON errors.
pub struct ApiQuery<T>(pub T);

impl<T, S> axum::extract::FromRequestParts<S> for ApiQuery<T>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(v)) => Ok(ApiQuery(v)),
            Err(e) => Err(ApiError::bad_request(
                format!("The query string does not parse: {}.", e.body_text()),
                "Check the types: limit is a number, dates are 2026-12-01 or RFC 3339.",
            )),
        }
    }
}

/// The API's fallback: a JSON 404 that lists where to look.
pub async fn not_found() -> ApiError {
    ApiError::not_found(
        "There is no such endpoint.",
        "The endpoints are listed in GET /api/openapi.json and on /api.",
    )
}

fn cursor_encode(kind: char, key: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("{kind}:{key}"))
}

/// The key inside a cursor of `kind`: `s` for ranked search results, `n` for lists by first
/// verification, `r` for lists by last run.
fn cursor_decode(c: Option<&str>, kind: char) -> Result<Option<String>, ApiError> {
    let Some(c) = c.filter(|c| !c.is_empty()) else {
        return Ok(None);
    };
    let bad = || {
        ApiError::bad_request(
            "The cursor is not one QED gave out for this query.",
            "Pass back next_cursor from the previous page exactly, with the same q and filters, or leave cursor out to start again.",
        )
    };
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(c)
        .map_err(|_| bad())?;
    let s = String::from_utf8(raw).map_err(|_| bad())?;
    s.strip_prefix(&format!("{kind}:"))
        .map(|k| Some(k.to_string()))
        .ok_or_else(bad)
}

/// One page of theorems for the API and MCP.
pub struct TheoremPage {
    pub rows: Vec<theorems::TheoremRow>,
    /// How many match, when QED can say cheaply: up to `search::MATCH_CAP` for a search, the
    /// project's or the field's count for a list.
    pub total: Option<i64>,
    /// True when more theorems match the words than QED ranked.
    pub capped: bool,
    /// True when no theorem matched every word, and these match some of them.
    pub partial: bool,
    pub sort: Option<theorems::Sort>,
    pub next_cursor: Option<String>,
}

/// What a caller asked for, as the REST API and the MCP tools receive it.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ListRequest {
    pub q: Option<String>,
    pub project: Option<String>,
    pub field: Option<String>,
    pub status: Option<String>,
    pub sort: Option<String>,
    pub first_verified_after: Option<String>,
    pub verified_after: Option<String>,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

/// The parameters `GET /api/v1/theorems` takes.
pub const LIST_PARAMS: &[&str] = &[
    "q",
    "project",
    "field",
    "status",
    "sort",
    "first_verified_after",
    "verified_after",
    "limit",
    "cursor",
];

fn some(v: &Option<String>) -> Option<&str> {
    v.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

/// A date as `2026-12-01` (midnight UTC) or RFC 3339.
pub fn parse_date(name: &str, v: &str) -> Result<chrono::DateTime<chrono::Utc>, ApiError> {
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(v) {
        return Ok(d.with_timezone(&chrono::Utc));
    }
    if let Ok(d) = chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d")
        && let Some(t) = d.and_hms_opt(0, 0, 0)
    {
        return Ok(t.and_utc());
    }
    Err(ApiError::bad_request(
        format!("{name} {v} is not a date."),
        format!("Give {name} as a day, 2026-12-01, or a time in RFC 3339, 2026-12-01T09:00:00Z."),
    ))
}

/// The project a caller named, in any letter case, or a 404 that suggests near slugs.
pub async fn resolve_project(st: &AppState, slug: &str) -> Result<registry::Project, ApiError> {
    if let Some(p) = registry::project_any_case(&st.db, slug).await? {
        return Ok(p);
    }
    let near = registry::project_suggestions(&st.db, slug, 3).await?;
    let hint = match near.first() {
        Some(n) => format!("Did you mean {n}? "),
        None => String::new(),
    };
    Err(ApiError::not_found(
        format!("QED has no project {slug}."),
        format!("{hint}GET /api/v1/projects lists every project with verified theorems."),
    )
    .mcp(format!(
        "{hint}Call search_theorems without a project to search them all."
    ))
    .suggest(near.into_iter().map(Value::String).collect()))
}

/// Ranked matches for `q`, or with no `q` the newest verified theorems (by first verification,
/// or by last run with `sort=last_verified`), filtered. Both page by keyset cursor.
pub async fn theorem_page(
    st: &AppState,
    req: &ListRequest,
    default_limit: i64,
) -> Result<TheoremPage, ApiError> {
    let limit = limit_of(req.limit, default_limit)?;
    let q = some(&req.q).unwrap_or("").to_string();
    if let Some(s) = some(&req.status)
        && !read::LISTED.contains(&s)
    {
        return Err(ApiError::bad_request(
            format!("status {s} is not listed."),
            "Use verified or conditional. Theorems that are pending or failed are not listed; a submission's status is at GET /api/v1/submissions/{id}.",
        ));
    }
    let field = some(&req.field);
    if let Some(f) = field
        && fields::field(f).is_none()
    {
        return Err(ApiError::bad_request(
            format!("There is no field {f}."),
            "Field ids look like mathematics/number-theory. GET /api/v1/fields lists them.",
        ));
    }
    let sort = match some(&req.sort) {
        None => None,
        Some(s) => Some(theorems::Sort::parse(s).ok_or_else(|| {
            ApiError::bad_request(
                format!("sort {s} is not known."),
                "Use first_verified (new results first, the default without q) or last_verified (latest runs first).",
            )
        })?),
    };
    let first_verified_after = some(&req.first_verified_after)
        .map(|v| parse_date("first_verified_after", v))
        .transpose()?;
    let verified_after = some(&req.verified_after)
        .map(|v| parse_date("verified_after", v))
        .transpose()?;
    let project = match some(&req.project) {
        Some(slug) => Some(resolve_project(st, slug).await?),
        None => None,
    };
    let cursor = some(&req.cursor);
    if !q.is_empty() && sort.is_none() {
        let filters = search::Filters {
            project: project.as_ref().map(|p| p.slug.clone()),
            field: field.map(fields::matching_ids),
            status: some(&req.status).map(String::from),
            first_verified_after,
            verified_after,
        };
        let after = match cursor_decode(cursor, 's')? {
            Some(k) => Some(search::SearchKey::decode(&k).ok_or_else(bad_cursor)?),
            None => None,
        };
        let r = search::search(&st.db, &q, &filters, after, limit).await?;
        return Ok(TheoremPage {
            total: Some(r.total),
            capped: r.capped,
            partial: r.partial,
            sort: None,
            next_cursor: r.next.map(|k| cursor_encode('s', &k.encode())),
            rows: r.rows,
        });
    }
    if !q.is_empty() {
        return Err(ApiError::bad_request(
            "sort applies to lists without q.",
            "Leave out sort to rank matches for q, or leave out q to list theorems by date.",
        ));
    }
    let sort = sort.unwrap_or_default();
    let kind = match sort {
        theorems::Sort::FirstVerified => 'n',
        theorems::Sort::LastVerified => 'r',
    };
    let after = match cursor_decode(cursor, kind)? {
        Some(k) => Some(theorems::RecentKey::decode(&k).ok_or_else(bad_cursor)?),
        None => None,
    };
    let filter = theorems::RecentFilter {
        project: project.as_ref().map(|p| p.id),
        fields: field.map(fields::matching_ids),
        status: some(&req.status).map(String::from),
        first_verified_after,
        verified_after,
    };
    let rows = theorems::recent_page(&st.db, &filter, sort, after, limit + 1).await?;
    let more = rows.len() as i64 > limit;
    let rows: Vec<_> = rows.into_iter().take(limit as usize).collect();
    let dated = first_verified_after.is_some() || verified_after.is_some();
    let total = match (&project, field, some(&req.status), dated) {
        (Some(p), None, None, false) => Some(p.theorems),
        (None, Some(f), None, false) => Some(stats::field(&st.db, f).await?),
        (None, None, None, false) => st.counts().await.ok().map(|c| c.verified + c.conditional),
        _ => None,
    };
    Ok(TheoremPage {
        next_cursor: if more {
            rows.last()
                .and_then(|r| theorems::RecentKey::of(r, sort))
                .map(|k| cursor_encode(kind, &k.encode()))
        } else {
            None
        },
        rows,
        total,
        capped: false,
        partial: false,
        sort: Some(sort),
    })
}

fn bad_cursor() -> ApiError {
    ApiError::bad_request(
        "The cursor is not one QED gave out.",
        "Pass back next_cursor exactly, or leave cursor out to start again.",
    )
}

/// The JSON of a page, the same over REST and MCP.
pub fn page_json(st: &AppState, page: &TheoremPage) -> Value {
    json!({
        "items": page.rows.iter().map(|x| item(st, x)).collect::<Vec<_>>(),
        "total": page.total,
        "total_is_lower_bound": page.capped,
        "order": match page.sort {
            None => "relevance",
            Some(s) => s.as_str(),
        },
        "matched": page.sort.is_none().then_some(if page.partial { "some words" } else { "every word" }),
        "next_cursor": page.next_cursor,
    })
}

fn limit_of(l: Option<i64>, default: i64) -> Result<i64, ApiError> {
    match l {
        None => Ok(default),
        Some(n) if (1..=100).contains(&n) => Ok(n),
        Some(n) => Err(ApiError::bad_request(
            format!("limit {n} is out of range."),
            "Use a limit from 1 to 100.",
        )),
    }
}

/// A theorem in a list.
/// A theorem as every list, search and lookup over REST and MCP returns it.
#[derive(Serialize)]
pub struct TheoremItem {
    pub project: String,
    pub name: String,
    /// `{project}/{name}`: the stable id of the theorem.
    pub slug: String,
    pub url: String,
    pub api_url: String,
    pub status: String,
    /// The declaration as Lean checked it: `theorem Name binders : type`.
    pub statement: String,
    pub module: Option<String>,
    /// When QED first verified it.
    pub first_verified_at: Option<String>,
    /// When QED last ran it.
    pub last_verified_at: Option<String>,
    pub kernels_accepted: usize,
    pub kernels: usize,
    /// Axioms beyond propext, Classical.choice and Quot.sound; empty for a verified theorem.
    pub nonstandard_axioms: Vec<String>,
    /// The run behind the status.
    pub verification: Option<VerificationRef>,
}

/// A run another record points to.
#[derive(Serialize)]
pub struct VerificationRef {
    pub id: Uuid,
    pub url: String,
    pub api_url: String,
}

/// A theorem another record points to.
#[derive(Serialize)]
pub struct TheoremRef {
    pub project: String,
    pub name: String,
    pub slug: String,
    pub url: String,
    pub api_url: String,
}

pub fn verification_ref(st: &AppState, id: Uuid) -> VerificationRef {
    VerificationRef {
        id,
        url: st.cfg.url(&format!("/v/{id}")),
        api_url: st.cfg.url(&format!("/api/v1/verifications/{id}")),
    }
}

/// A reference from a slug, `{project}/{name}`.
pub fn theorem_ref(st: &AppState, project: &str, name: &str) -> TheoremRef {
    let path = util::theorem_path(project, name);
    TheoremRef {
        project: project.to_string(),
        name: name.to_string(),
        slug: format!("{project}/{name}"),
        url: st.cfg.url(&path),
        api_url: st.cfg.url(&format!(
            "/api/v1/theorems{}",
            path.trim_start_matches("/t")
        )),
    }
}

pub fn item(st: &AppState, r: &theorems::TheoremRow) -> TheoremItem {
    let ks = kernels::from_json(r.kernels.as_ref().unwrap_or(&Value::Null));
    let (acc, _, _) = kernels::summary(&ks);
    let at = theorem_ref(st, &r.project_slug, &r.name);
    TheoremItem {
        project: at.project,
        name: at.name,
        slug: r.slug.clone(),
        url: at.url,
        api_url: at.api_url,
        status: r.status.clone(),
        statement: crate::render::lean_statement(
            r.kind.as_deref().unwrap_or("theorem"),
            &r.name,
            r.type_text.as_deref().unwrap_or(""),
        ),
        module: r.module.clone(),
        first_verified_at: r.first_verified_at.as_ref().map(util::rfc3339),
        last_verified_at: r.last_verified_at.as_ref().map(util::rfc3339),
        kernels_accepted: acc,
        kernels: ks.len(),
        nonstandard_axioms: r
            .axioms
            .iter()
            .flatten()
            .filter(|a| !read::is_standard_axiom(a))
            .cloned()
            .collect(),
        verification: r.verification_id.map(|v| verification_ref(st, v)),
    }
}

/// `GET /api/v1/theorems`
pub async fn list_theorems(
    State(st): State<Shared>,
    ApiQuery(q): ApiQuery<ListRequest>,
) -> ApiResult {
    let page = theorem_page(&st, &q, 20).await?;
    let mut out = page_json(&st, &page);
    let text = q.q.clone().unwrap_or_default();
    if q.cursor.is_none() && text.trim().len() >= 3 {
        out["similar_in_meaning"] = json!(similar_in_meaning(&st, &text, &q, &page.rows).await?);
    }
    ok(out)
}

/// Theorems PISA's search by meaning finds for `q` that the ranked page does not already hold,
/// with the same project, field and status filters. Empty when PISA does not answer.
pub async fn similar_in_meaning(
    st: &AppState,
    q: &str,
    req: &ListRequest,
    shown: &[theorems::TheoremRow],
) -> Result<Vec<Value>, ApiError> {
    let Ok(hits) = st.pisa.search(q, 10).await else {
        return Ok(vec![]);
    };
    let names: Vec<String> = hits
        .into_iter()
        .map(|h| h.name)
        .filter(|n| !shown.iter().any(|x| &x.name == n))
        .collect();
    let project = match some(&req.project) {
        Some(p) => Some(resolve_project(st, p).await?.slug),
        None => None,
    };
    let fields = some(&req.field).map(fields::matching_ids);
    let status = some(&req.status);
    Ok(search::by_exact_names(&st.db, &names)
        .await?
        .iter()
        .filter(|r| project.as_ref().is_none_or(|p| &r.project_slug == p))
        .filter(|r| {
            fields
                .as_ref()
                .is_none_or(|f| r.fields.iter().any(|x| f.contains(x)))
        })
        .filter(|r| status.is_none_or(|s| r.status == s))
        .take(5)
        .map(|r| {
            let mut v = json!(item(st, r));
            v["match"] = json!("similar in meaning (PISA search)");
            v
        })
        .collect())
}

/// The full JSON of a theorem, shared with MCP.
pub async fn theorem_json(st: &AppState, project: &str, name: &str) -> Result<Value, ApiError> {
    let p = resolve_project(st, project).await?;
    let Some(t) = theorems::detail(&st.db, &format!("{}/{name}", p.slug)).await? else {
        let near = nearby(st, Some(&p.slug), name).await?;
        let hint = match near.first() {
            Some(n) => format!("Did you mean {}? ", n["name"].as_str().unwrap_or("")),
            None => String::new(),
        };
        return Err(ApiError::not_found(
            format!("QED has no theorem {name} in {}.", p.slug),
            format!(
                "{hint}Search with GET /api/v1/theorems?q={}. QED keeps a record of every theorem it has run, listed or not.",
                util::q(name)
            ),
        )
        .mcp(format!("{hint}Call search_theorems with query \"{name}\"."))
        .suggest(near));
    };
    let listed = read::LISTED.contains(&t.status.as_str());
    let ks = kernels::from_json(t.kernels.as_ref().unwrap_or(&Value::Null));
    let (acc, _, _) = kernels::summary(&ks);
    let uses = t.uses.clone().unwrap_or_default();
    let deps = theorems::by_names(&st.db, &uses, t.project_id).await?;
    let (dependents, dep_total) = theorems::dependents(&st.db, &t.name, 50).await?;
    let runs = theorems::runs(&st.db, t.project_id, &t.name, t.verification_id).await?;
    let axioms = t.axioms.clone().unwrap_or_default();
    let kind = t.kind.clone().unwrap_or_else(|| "theorem".into());
    let at = theorem_ref(st, &t.project_slug, &t.name);
    let mut v = json!(TheoremItem {
        project: at.project,
        name: at.name,
        slug: t.slug.clone(),
        url: at.url,
        api_url: at.api_url,
        status: t.status.clone(),
        statement: crate::render::lean_statement(
            &kind,
            &t.name,
            t.type_text.as_deref().unwrap_or("")
        ),
        module: t.module.clone(),
        first_verified_at: t.first_verified_at.as_ref().map(util::rfc3339),
        last_verified_at: t.last_verified_at.as_ref().map(util::rfc3339),
        kernels_accepted: acc,
        kernels: ks.len(),
        nonstandard_axioms: axioms
            .iter()
            .filter(|a| !read::is_standard_axiom(a))
            .cloned()
            .collect(),
        verification: t.verification_id.map(|id| verification_ref(st, id)),
    });
    if let Some(id) = t.verification_id {
        v["verification"] = json!({
            "id": id, "url": st.cfg.url(&format!("/v/{id}")), "api_url": st.cfg.url(&format!("/api/v1/verifications/{id}")),
            "result": t.verification_result, "finished_at": t.finished_at.as_ref().map(util::rfc3339),
            "attestation_sha256": t.attestation_sha256, "log_seq": t.log_seq, "fixture": t.fixture.unwrap_or(false)
        });
    }
    let (doi, reviews) = match &t.statement_sha256 {
        Some(h) if listed => (
            read::trust::theorem_doi(&st.db, t.id, h).await?,
            read::trust::model_reviews(&st.db, t.id, h).await?,
        ),
        _ => (None, vec![]),
    };
    let note = match t.status.as_str() {
        "verified" | "conditional" => {
            "QED checked this Lean statement. It did not check whether the statement means what its authors or any informal text say."
        }
        "failed" => {
            "QED's latest run of this theorem did not pass, so it is not listed. The run says which step failed."
        }
        "incomplete" => "The proof uses sorry, so QED does not list this theorem.",
        "unchecked" => {
            "Fewer kernels accepted this theorem than QED's listing rule needs (docs/verification.md), so it is not listed. The run shows each kernel's verdict."
        }
        _ => "QED has not finished a run of this theorem, so it is not listed.",
    };
    let more = json!({
        "listed": listed,
        "note": note,
        "doi": doi,
        "doi_url": doi.as_ref().map(|d| format!("https://doi.org/{d}")),
        "model_reviews": model_reviews_json(&reviews),
        "kind": kind,
        "type_sha256": t.type_sha256,
        "statement_sha256": t.statement_sha256,
        "title": t.title,
        "docstring": t.docstring,
        "docstring_is_authors": true,
        "file": t.file.clone().or_else(|| t.module.as_deref().map(util::module_file)),
        "line": t.line,
        "source_url": match (&t.repository(), &t.commit(), &t.module) {
            (Some(r), Some(c), Some(m)) => util::source_url(r, c, &t.file.clone().unwrap_or_else(|| util::module_file(m)), t.line),
            _ => None,
        },
        "axioms": axioms,
        "kernel_verdicts": ks.iter().map(|k| json!({"name": k.name, "verdict": k.verdict, "recorded": k.recorded, "version": k.version, "seconds": k.seconds})).collect::<Vec<_>>(),
        "environment": {"id": t.environment_id, "toolchain": t.toolchain, "packages": t.packages, "image_digest": t.image_digest, "verifier": t.verifier_version},
        "commit": t.commit(),
        "pair_files": t.candidate_upstream.as_ref().map(|up| {
            let at = |key: &str| -> Value {
                match (up.get(key).and_then(|p| p.as_str()), t.repository(), t.commit()) {
                    (Some(p), Some(r), Some(c)) => json!({"path": p, "url": util::source_url(&r, &c, p, None)}),
                    (Some(p), _, _) => json!({"path": p}),
                    _ => Value::Null,
                }
            };
            json!({"statement": at("statement_path"), "proof": at("proof_path")})
        }),
        "credit": t.candidate_credit.as_ref().map(|c| json!({"as_recorded_by_repository": c, "note": "The repository's own record. QED did not check it."})),
        "project_info": {"slug": t.project_slug, "name": t.project_name, "repository": t.repository(), "homepage": t.project_homepage, "licence": t.project_licence, "url": st.cfg.url(&format!("/p/{}", util::seg(&t.project_slug)))},
        "source": {"id": t.source_id, "name": t.source_name, "url": t.source_url, "licence": t.source_licence},
        "uses": uses,
        "uses_listed": deps.iter().filter(|d| d.name != t.name).map(|d| theorem_ref(st, &d.project_slug, &d.name)).collect::<Vec<_>>(),
        "used_by": {"total": dep_total, "total_is_lower_bound": dep_total >= theorems::DEPENDENTS_CAP,
                    "items": dependents.iter().map(|d| theorem_ref(st, &d.project_slug, &d.name)).collect::<Vec<_>>()},
        "runs": runs.iter().map(|r| json!({
            "verification": verification_ref(st, r.verification_id), "result": r.result, "finished_at": util::rfc3339(&r.finished_at),
            "toolchain": r.toolchain, "environment": r.environment_id, "log_seq": r.log_seq, "fixture": r.fixture,
            "kernels": kernels::from_json(&r.kernels).iter().map(|k| json!({"name": k.name, "verdict": k.verdict})).collect::<Vec<_>>()
        })).collect::<Vec<_>>(),
        "badge": st.cfg.url(&format!("/badge/{}/{}.svg", util::seg(&t.project_slug), util::seg(&t.name))),
    });
    if let (Some(o), Some(m)) = (v.as_object_mut(), more.as_object()) {
        o.extend(m.clone());
    }
    Ok(v)
}

/// Model reviews as theorem records carry them: beside `status`, never part of it (ADR 0001).
pub fn model_reviews_json(reviews: &[read::trust::ModelReview]) -> Value {
    json!({
        "note": "Opinions of language models on whether the Lean statement matches its authors' description. They are not checks: the status does not depend on them, and QED does not vouch for them.",
        "agree": read::trust::agree(reviews),
        "items": reviews.iter().map(|r| json!({
            "provider": r.provider, "model": r.model, "model_version": r.model_version,
            "prompt_version": r.prompt_version, "date": util::rfc3339(&r.completed_at),
            "faithful": r.faithful, "says": r.says(), "summary": r.summary(),
            "issues": r.output.get("issues").cloned().unwrap_or(Value::Array(vec![])),
        })).collect::<Vec<_>>(),
    })
}

/// Up to three listed theorems whose names are close to `name`, as references.
pub async fn nearby(
    st: &AppState,
    project: Option<&str>,
    name: &str,
) -> Result<Vec<Value>, ApiError> {
    let filters = search::Filters {
        project: project.map(String::from),
        ..Default::default()
    };
    let r = search::search(&st.db, name, &filters, None, 3).await?;
    Ok(r.rows
        .iter()
        .map(|x| json!(theorem_ref(st, &x.project_slug, &x.name)))
        .collect())
}

/// `GET /api/v1/theorems/{project}/{name}`
pub async fn get_theorem(
    State(st): State<Shared>,
    Path((project, name)): Path<(String, String)>,
) -> ApiResult {
    ok(theorem_json(&st, &project, &name).await?)
}

/// The full JSON of a verification, shared with MCP.
pub async fn verification_json(st: &AppState, id: &str) -> Result<Value, ApiError> {
    let uuid = Uuid::parse_str(id).map_err(|_| {
        ApiError::bad_request(
            format!("{id} is not a verification id."),
            "Verification ids are UUIDs. A theorem's record names its verification.",
        )
        .mcp("Pass the verification.id that get_theorem or search_theorems returned.")
    })?;
    let Some(v) = verifications::get(&st.db, uuid).await? else {
        return Err(ApiError::not_found(
            format!("QED has no verification {id}."),
            "GET /api/v1/log/entries lists every sealed verification.",
        )
        .mcp("Call get_theorem; its verification.id names the run behind the theorem."));
    };
    let steps = runs::steps(&st.db, v.id, &v.attestation).await?;
    let head = match v.log_seq {
        Some(s) => qlog::head_covering(&st.db, s).await?,
        None => None,
    };
    let witnesses = runs::witnesses(&st.db, v.id).await?;
    let ks = kernels::from_json(&v.kernels);
    Ok(json!({
        "id": v.id,
        "url": st.cfg.url(&format!("/v/{}", v.id)),
        "result": v.result,
        "reason": v.reason,
        "fixture": v.fixture,
        "started_at": util::rfc3339(&v.started_at),
        "finished_at": util::rfc3339(&v.finished_at),
        "verifier": v.verifier_version,
        "subject": {"project": v.project_slug, "commit": v.commit, "candidate": v.candidate_external_id, "kind": v.candidate_kind.clone().unwrap_or_else(|| if v.build_id.is_some() {"build".into()} else {"pair".into()})},
        "environment": {"id": v.environment_id, "toolchain": v.toolchain, "packages": v.packages, "image_digest": v.image_digest},
        "kernels": ks.iter().map(|k| json!({"name": k.name, "verdict": k.verdict, "recorded": k.recorded, "version": k.version, "seconds": k.seconds, "reason": k.reason})).collect::<Vec<_>>(),
        "steps": steps.iter().map(|s| json!({
            "index": s.index, "key": s.key, "name": s.name, "status": s.status, "exit_code": s.exit_code,
            "seconds": s.seconds, "started_at": s.started_at, "finished_at": s.finished_at, "image_digest": s.image_digest,
            "command": s.command, "outputs": s.outputs.iter().cloned().collect::<std::collections::BTreeMap<_, _>>(),
            "log_truncated": s.log_truncated, "log_sha256": s.log_sha256,
            "log_url": st.cfg.url(&format!("/api/v1/verifications/{}/steps/{}/log", v.id, s.index))
        })).collect::<Vec<_>>(),
        "declarations": v.declarations,
        "attestation_sha256": v.attestation_sha256,
        "attestation": v.attestation,
        "log": {"seq": v.log_seq, "entry_sha256": v.entry_sha256, "prev": v.prev},
        "head": head.as_ref().map(|h| head_json(st, h)),
        "witnesses": witnesses.iter().map(|w| json!({"name": w.witness_name, "key_fingerprint": w.key_fingerprint, "signature_valid": w.signature_valid, "qed_operated": w.qed_operated, "result": w.result})).collect::<Vec<_>>(),
    }))
}

pub fn head_json(st: &AppState, h: &qlog::Head) -> Value {
    json!({
        "seq": h.seq, "head": h.head, "key_id": h.key_id, "signature": h.signature,
        "signature_base64": hex::decode(&h.signature).map(|b| base64::engine::general_purpose::STANDARD.encode(b)).unwrap_or_default(),
        "signed_message": h.message(), "signature_valid": head_valid(st, h), "created_at": h.created_at,
        "rekor": h.rekor.as_ref().map(|r| json!({"log_index": r.log_index, "uuid": r.uuid, "integrated_time": r.integrated_time,
            "url": r.url.clone().unwrap_or_else(|| format!("https://search.sigstore.dev/?logIndex={}", r.log_index))})),
        "public_key_url": st.cfg.url("/log/key.pem"),
    })
}

/// `GET /api/v1/verifications/{id}`
pub async fn get_verification(State(st): State<Shared>, Path(id): Path<String>) -> ApiResult {
    ok(verification_json(&st, &id).await?)
}

/// One step's log as text, and whether it was cut. Shared with MCP.
pub async fn step_log_text(st: &AppState, id: &str, n: usize) -> Result<(String, bool), ApiError> {
    let uuid = Uuid::parse_str(id).map_err(|_| {
        ApiError::bad_request(
            format!("{id} is not a verification id."),
            "Verification ids are UUIDs.",
        )
        .mcp("Pass the verification.id that get_theorem or search_theorems returned.")
    })?;
    let Some(v) = verifications::get(&st.db, uuid).await? else {
        return Err(ApiError::not_found(
            format!("QED has no verification {id}."),
            "GET /api/v1/log/entries lists every sealed verification.",
        )
        .mcp("Call get_theorem; its verification.id names the run behind the theorem."));
    };
    let steps = runs::steps(&st.db, v.id, &v.attestation).await?;
    let Some(s) = steps.iter().find(|s| s.index == n) else {
        return Err(ApiError::not_found(
            format!("Verification {id} has no step {n}."),
            format!("Steps are numbered 1 to {}.", steps.len()),
        ));
    };
    let Some(log) = runs::step_log(&st.db, st.blobs.as_deref(), s, &v.attestation).await? else {
        return Err(ApiError::not_found(
            format!("Step {n} kept no log."),
            "The step list in GET /api/v1/verifications/{id} says which steps have logs.",
        )
        .mcp("Call get_verification; its steps say which ones kept a log."));
    };
    Ok((crate::render::strip_ansi(&log.text), log.truncated))
}

/// `GET /api/v1/verifications/{id}/steps/{n}/log`
pub async fn get_step_log(
    State(st): State<Shared>,
    Path((id, n)): Path<(String, usize)>,
) -> ApiResult {
    let (text, truncated) = step_log_text(&st, &id, n).await?;
    let mut r = ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response();
    r.headers_mut().insert(
        "x-qed-log-truncated",
        HeaderValue::from_static(if truncated { "true" } else { "false" }),
    );
    Ok(r)
}

/// `GET /api/v1/verifications/{id}/files/{name}`: a pair's challenge or solution.
pub async fn get_file(
    State(st): State<Shared>,
    Path((id, name)): Path<(String, String)>,
) -> ApiResult {
    let uuid = Uuid::parse_str(&id).map_err(|_| {
        ApiError::bad_request(
            format!("{id} is not a verification id."),
            "Verification ids are UUIDs.",
        )
    })?;
    let Some(v) = verifications::get(&st.db, uuid).await? else {
        return Err(ApiError::not_found(
            format!("QED has no verification {id}."),
            "GET /api/v1/log/entries lists every sealed verification.",
        ));
    };
    let files = v
        .candidate_payload
        .as_ref()
        .and_then(|p| p.get("files"))
        .and_then(|f| f.as_object());
    match files.and_then(|f| f.get(&name)).and_then(|x| x.as_str()) {
        Some(text) => Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text.to_string()).into_response()),
        None => Err(ApiError::not_found(
            format!("Verification {id} has no file {name}."),
            match files {
                Some(f) => format!("Its files are: {}.", f.keys().cloned().collect::<Vec<_>>().join(", ")),
                None => "Only pairs submitted to QED keep their files here. A build's files are in its repository at the verified commit.".into(),
            },
        )),
    }
}

/// `GET /api/v1/log/head`
pub async fn log_head(State(st): State<Shared>) -> ApiResult {
    match qlog::latest_head(&st.db).await? {
        Some(h) => ok(head_json(&st, &h)),
        None => Err(ApiError::not_found(
            "No head has been signed yet.",
            "Heads are signed every hour once the log has entries.",
        )),
    }
}

#[derive(Deserialize, Default)]
pub struct EntriesQuery {
    pub after: Option<i64>,
    pub limit: Option<i64>,
}

/// `GET /api/v1/log/entries`
pub async fn log_entries(
    State(st): State<Shared>,
    ApiQuery(q): ApiQuery<EntriesQuery>,
) -> ApiResult {
    let limit = match q.limit {
        None => 100,
        Some(n) if (1..=1000).contains(&n) => n,
        Some(n) => {
            return Err(ApiError::bad_request(
                format!("limit {n} is out of range."),
                "Use a limit from 1 to 1000.",
            ));
        }
    };
    let after = q.after.unwrap_or(0);
    let es = qlog::entries_after(&st.db, after, limit).await?;
    let next = (es.len() as i64 == limit)
        .then(|| es.last().map(|e| e.seq))
        .flatten();
    ok(json!({
        "entries": es.iter().map(entry_json).collect::<Vec<_>>(),
        "next_after": next,
        "hash": "entry_sha256 = SHA-256 of the JSON {\"attestation_sha256\":…,\"prev\":…,\"seq\":…} with sorted keys and no whitespace",
    }))
}

fn entry_json(e: &qlog::Entry) -> Value {
    json!({"seq": e.seq, "prev": e.prev, "attestation_sha256": e.attestation_sha256, "entry_sha256": e.entry_sha256,
           "verification_id": e.verification_id, "result": e.result, "logged_at": util::rfc3339(&e.created_at), "fixture": e.fixture})
}

/// `GET /api/v1/log/entries/{seq}`
pub async fn log_entry(State(st): State<Shared>, Path(seq): Path<i64>) -> ApiResult {
    match qlog::entry(&st.db, seq).await? {
        Some(e) => ok(entry_json(&e)),
        None => Err(ApiError::not_found(
            format!("The log has no entry {seq}."),
            "GET /api/v1/log/head gives the newest signed position.",
        )),
    }
}

/// `GET /api/v1/sources`
pub async fn list_sources(State(st): State<Shared>) -> ApiResult {
    ok(json!({"items": sources_json(&st).await?}))
}

pub async fn sources_json(st: &AppState) -> Result<Vec<Value>, ApiError> {
    Ok(registry::sources(&st.db)
        .await?
        .iter()
        .map(|s| source_json(st, s))
        .collect())
}

fn source_json(st: &AppState, s: &registry::Source) -> Value {
    json!({"id": s.id, "name": s.name, "kind": s.kind, "url": s.url, "licence": s.licence, "description": s.description,
           "verified_theorems": s.theorems, "projects": s.projects,
           "candidates": {"total": s.candidates, "waiting": s.candidates_pending, "verified": s.candidates_verified, "not_passed": s.candidates_failed},
           "last_verified_at": s.last_verified_at.as_ref().map(util::rfc3339), "page": st.cfg.url(&format!("/s/{}", util::seg(&s.id)))})
}

/// `GET /api/v1/sources/{id}`
pub async fn get_source(State(st): State<Shared>, Path(id): Path<String>) -> ApiResult {
    match registry::source(&st.db, &id).await? {
        Some(s) => ok(source_json(&st, &s)),
        None => Err(ApiError::not_found(
            format!("QED has no source {id}."),
            "GET /api/v1/sources lists them.",
        )),
    }
}

fn project_json(st: &AppState, p: &registry::Project) -> Value {
    json!({"slug": p.slug, "name": p.name, "source": p.source_id, "repository": p.repo_url, "homepage": p.homepage, "licence": p.licence,
           "description": p.description, "verified_theorems": p.theorems, "conditional": p.conditional,
           "latest_commit": p.latest_commit, "latest_toolchain": p.latest_toolchain,
           "last_verified_at": p.last_verified_at.as_ref().map(util::rfc3339), "page": st.cfg.url(&format!("/p/{}", util::seg(&p.slug)))})
}

/// `GET /api/v1/projects`
pub async fn list_projects(State(st): State<Shared>) -> ApiResult {
    let ps = registry::projects(&st.db, None).await?;
    ok(json!({"items": ps.iter().map(|p| project_json(&st, p)).collect::<Vec<_>>()}))
}

/// `GET /api/v1/projects/{slug}`
pub async fn get_project(State(st): State<Shared>, Path(slug): Path<String>) -> ApiResult {
    match registry::project(&st.db, &slug).await? {
        Some(p) => ok(project_json(&st, &p)),
        None => Err(ApiError::not_found(
            format!("QED has no project {slug}."),
            "GET /api/v1/projects lists projects with verified theorems.",
        )),
    }
}

/// `GET /api/v1/fields`
pub async fn list_fields(State(st): State<Shared>) -> ApiResult {
    let fc = registry::field_counts(&st.db).await?;
    let count = |id: &str| -> i64 { qed_core::read::stats::count_in(&fc, id) };
    ok(
        json!({"items": fields::FIELDS.iter().map(|f| json!({"id": f.id, "name": f.name, "parent": if f.is_top() { None } else { Some(f.top()) }, "verified_theorems": count(f.id), "page": st.cfg.url(&format!("/f/{}", f.id))})).collect::<Vec<_>>()}),
    )
}

/// The body of `POST /api/v1/submissions`.
#[derive(Deserialize)]
pub struct SubmissionBody {
    pub kind: Option<String>,
    pub repository: Option<String>,
    pub commit: Option<String>,
    pub challenge: Option<String>,
    pub solution: Option<String>,
}

/// Submit through the API or MCP, with the submission limit.
pub async fn create_submission(
    st: &AppState,
    ip: &str,
    b: SubmissionBody,
    via: Via,
) -> Result<(Value, Decision), ApiError> {
    let d = st.limiter.hit(ratelimit::SUBMIT, ip);
    if !d.allowed {
        return Err(ApiError::limited(&d, "submissions an hour"));
    }
    let hash = submit::ip_hash(&st.cfg.ip_salt, ip);
    let r = match b.kind.as_deref() {
        Some("repository") => {
            submit::repository(
                &st.db,
                st.repo_files.as_ref(),
                b.repository.as_deref().unwrap_or(""),
                b.commit.as_deref().unwrap_or(""),
                via,
                &hash,
            )
            .await?
        }
        Some("pair") => submit::pair(
            b.challenge.as_deref().unwrap_or(""),
            b.solution.as_deref().unwrap_or(""),
        ),
        other => {
            return Err(ApiError::bad_request(
                format!(
                    "kind must be repository or pair, not {}.",
                    other.unwrap_or("missing")
                ),
                "Send {\"kind\": \"repository\", \"repository\": URL, \"commit\": HASH} or {\"kind\": \"pair\", \"challenge\": TEXT, \"solution\": TEXT}.",
            ));
        }
    };
    let c = r.map_err(ApiError::invalid)?;
    Ok((
        json!({
            "submission_id": c.submission_id,
            "candidate_id": c.candidate_id,
            "state": c.state,
            "already_submitted": c.existing,
            "status_url": st.cfg.url(&format!("/submit/{}", c.submission_id)),
            "api_url": st.cfg.url(&format!("/api/v1/submissions/{}", c.submission_id)),
            "next": "QED verifies submissions in queue order. Follow this one with GET api_url or the MCP tool get_submission, or open status_url.",
        }),
        d,
    ))
}

/// `POST /api/v1/submissions`
pub async fn post_submission(
    State(st): State<Shared>,
    Peer(peer): Peer,
    headers: HeaderMap,
    body: Result<Json<SubmissionBody>, axum::extract::rejection::JsonRejection>,
) -> ApiResult {
    let Json(b) = body.map_err(|e| {
        ApiError::bad_request(
            format!("The body is not the JSON QED expects: {}", e.body_text()),
            "Send Content-Type: application/json with kind and its fields.",
        )
    })?;
    let ip = client_ip(&headers, peer, st.cfg.trust_proxy);
    let (v, d) = create_submission(&st, &ip, b, Via::Api).await?;
    let mut r = (StatusCode::ACCEPTED, Json(v)).into_response();
    for (k, val) in d.headers() {
        if let Ok(val) = HeaderValue::from_str(&val) {
            r.headers_mut().insert(k, val);
        }
    }
    Ok(r)
}

/// `GET /api/v1/submissions/{id}`
/// Where a submission stands. Shared with MCP.
pub async fn submission_json(st: &AppState, id: &str) -> Result<Value, ApiError> {
    let uuid = Uuid::parse_str(id).map_err(|_| {
        ApiError::bad_request(
            format!("{id} is not a submission id."),
            "Use the submission_id QED returned.",
        )
        .mcp("Pass the submission_id that submit_repository or submit_pair returned.")
    })?;
    let Some(s) = submissions::get(&st.db, uuid).await? else {
        return Err(ApiError::not_found(
            format!("QED has no submission {id}."),
            "Use the submission_id QED returned when you submitted.",
        )
        .mcp("Pass the submission_id that submit_repository or submit_pair returned."));
    };
    let runs = match s.candidate_id {
        Some(c) => submissions::runs(&st.db, c).await?,
        None => vec![],
    };
    let theorems = match s.candidate_id {
        Some(c) => submissions::listed_theorems(&st.db, c).await?,
        None => vec![],
    };
    let position = submissions::queue_position(&st.db, s.candidate_id.unwrap_or_default()).await?;
    let finished = matches!(
        s.state.as_deref(),
        Some("verified" | "failed" | "fault" | "skipped")
    );
    let (listed, not_listed): (Vec<_>, Vec<_>) = theorems
        .iter()
        .partition(|(_, _, status)| read::LISTED.contains(&status.as_str()));
    let refs = |v: &[&(String, String, String)]| -> Vec<Value> {
        v.iter()
            .map(|(slug, name, status)| {
                let project = slug.split_once('/').map(|(p, _)| p).unwrap_or("");
                let mut r = json!(theorem_ref(st, project, name));
                r["status"] = json!(status);
                r
            })
            .collect()
    };
    Ok(json!({
        "id": s.id, "via": s.via, "created_at": util::rfc3339(&s.created_at), "kind": s.kind, "state": s.state, "reason": s.reason,
        "finished": finished,
        "queue_position": position,
        "poll_after_seconds": (!finished).then_some(30),
        "runs": runs.iter().map(|r| json!({"verification": verification_ref(st, r.id), "result": r.result, "reason": r.reason, "finished_at": util::rfc3339(&r.finished_at)})).collect::<Vec<_>>(),
        "listed": refs(&listed),
        "not_listed": refs(&not_listed),
        "status_url": st.cfg.url(&format!("/submit/{}", s.id)),
    }))
}

/// `GET /api/v1/submissions/{id}`
pub async fn get_submission(State(st): State<Shared>, Path(id): Path<String>) -> ApiResult {
    let mut r = Json(submission_json(&st, &id).await?).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(r)
}

/// Check one Lean file through PISA, with the check limit. Shared with MCP.
pub async fn check(
    st: &AppState,
    ip: &str,
    req: CheckRequest,
) -> Result<(Value, Decision), ApiError> {
    let d = st.limiter.hit(ratelimit::CHECK, ip);
    if !d.allowed {
        return Err(ApiError::limited(&d, "Lean checks a minute"));
    }
    if req.code.trim().is_empty() {
        return Err(ApiError::bad_request(
            "code is empty.",
            "Send the Lean file to check in code.",
        ));
    }
    if req.code.len() > submit::MAX_FILE {
        return Err(ApiError::bad_request(
            format!(
                "code is {} kB; the limit is {} kB.",
                req.code.len() / 1024,
                submit::MAX_FILE / 1024
            ),
            "Check a smaller file, or submit a repository.",
        ));
    }
    if req.timeout.is_some_and(|t| !(1..=300).contains(&t)) {
        return Err(ApiError::bad_request(
            "timeout must be from 1 to 300 seconds.",
            "Leave timeout out to use PISA's default of 60.",
        ));
    }
    match st.pisa.check(req).await {
        Ok(mut v) => {
            v["note"] = json!("PISA checked this file. QED does not list or log the result.");
            Ok((v, d))
        }
        Err(e) => {
            let mut a = match e.kind.as_str() {
                "not_available" => ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "not_available",
                    format!("{} QED did not check this file.", e.message),
                    "To have QED verify Lean code, submit a repository and commit with POST /api/v1/submissions (MCP: submit_repository).",
                ),
                "capacity" => ApiError::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limited",
                    format!("PISA has no free worker: {}", e.message),
                    "Send the check again in a minute.",
                ),
                "bad_request" | "policy" | "lean" => ApiError::bad_request(
                    format!("PISA refused the code: {}", e.message),
                    "Fix the code and send it again.",
                ),
                _ => ApiError::unavailable(
                    format!("PISA did not answer: {}", e.message),
                    "Send the check again in a minute.",
                ),
            };
            if let Some(r) = e.retry_after {
                a.header("retry-after", r.to_string());
            }
            Err(a)
        }
    }
}

/// `POST /api/v1/check`
pub async fn post_check(
    State(st): State<Shared>,
    Peer(peer): Peer,
    headers: HeaderMap,
    body: Result<Json<CheckRequest>, axum::extract::rejection::JsonRejection>,
) -> ApiResult {
    let Json(req) = body.map_err(|e| {
        ApiError::bad_request(
            format!("The body is not the JSON QED expects: {}", e.body_text()),
            "Send {\"code\": \"<Lean file>\"} with Content-Type: application/json.",
        )
    })?;
    let ip = client_ip(&headers, peer, st.cfg.trust_proxy);
    let (v, d) = check(&st, &ip, req).await?;
    let mut r = Json(v).into_response();
    for (k, val) in d.headers() {
        if let Ok(val) = HeaderValue::from_str(&val) {
            r.headers_mut().insert(k, val);
        }
    }
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(r)
}

/// `POST /api/v1/witness-runs`: accepted only once the engine's table exists.
pub async fn post_witness(
    State(st): State<Shared>,
    Peer(peer): Peer,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> ApiResult {
    let ip = client_ip(&headers, peer, st.cfg.trust_proxy);
    let d = st.limiter.hit(ratelimit::WITNESS, &ip);
    if !d.allowed {
        return Err(ApiError::limited(&d, "witness runs an hour"));
    }
    let sub: qed_core::witness::SignedWitnessRun = serde_json::from_slice(&body).map_err(|e| {
        ApiError::bad_request(
            format!("The body is not a signed witness run: {e}"),
            "Send the file `qed-verify witness run` wrote, unchanged.",
        )
    })?;
    use qed_core::db::witness::SubmitError;
    match qed_core::db::witness::submit(&st.db, &sub).await {
        Ok((id, agreement)) => {
            let verification: Option<uuid::Uuid> =
                sqlx::query_scalar("select verification_id from witness_runs where id = $1")
                    .bind(id)
                    .fetch_one(&st.db)
                    .await?;
            let mut r = Json(json!({
                "id": id,
                "agreement": agreement.as_ref().map(|a| a.verdict).map(|v| serde_json::to_value(v).unwrap_or_default()),
                "compared_with": verification.map(|v| verification_ref(&st, v)),
                "detail": agreement,
            }))
            .into_response();
            *r.status_mut() = StatusCode::CREATED;
            Ok(r)
        }
        Err(e @ SubmitError::UnknownWitness(_)) => Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            e.code(),
            e.to_string(),
            "Register the witness's public key first; /witness says how.",
        )),
        Err(e @ SubmitError::Refused(_)) => Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            e.code(),
            e.to_string(),
            "Send the file qed-verify wrote without changing it, signed with the registered key.",
        )),
        Err(e @ SubmitError::Duplicate) => Err(ApiError::new(
            StatusCode::CONFLICT,
            e.code(),
            e.to_string(),
            "Nothing to do: QED has this run already. The run page of the verification shows it.",
        )),
        Err(SubmitError::Other(e)) => {
            tracing::error!(error = %e, "storing a witness run failed");
            Err(ApiError::unavailable(
                "The witness run could not be stored.",
                "Try again in a minute; the status page says whether the database is up.",
            ))
        }
    }
}

/// `GET /api/v1/status`
pub async fn status(State(st): State<Shared>) -> ApiResult {
    let q = registry::queue(&st.db).await?;
    let c = st.counts().await?;
    let pisa = st.pisa.health().await;
    let head = qlog::latest_head(&st.db).await?;
    let mut r = Json(json!({
        "database": "ok",
        "pisa": pisa,
        "counts": c,
        "queue": {
            "jobs": q.jobs.iter().map(|(k, s, n)| json!({"kind": k, "state": s, "count": n})).collect::<Vec<_>>(),
            "oldest_queued": q.oldest_queued.as_ref().map(util::rfc3339),
            "failed_last_day": q.failed_last_day,
        },
        "workers": q.workers.iter().map(|(w, t)| json!({"name": w, "last_locked_at": util::rfc3339(t)})).collect::<Vec<_>>(),
        "candidates": q.candidates.iter().map(|(s, n)| json!({"state": s, "count": n})).collect::<Vec<_>>(),
        "last_verification_at": q.last_verification.as_ref().map(util::rfc3339),
        "verifications_last_day": q.verifications_last_day,
        "log_head": head.as_ref().map(|h| head_json(&st, h)),
        "fixtures": st.has_fixtures(),
    }))
    .into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    Ok(r)
}

/// `GET /api/openapi.json`
pub async fn openapi(State(st): State<Shared>) -> Response {
    let doc = crate::openapi::document(&st.cfg.origin);
    let mut r = Json(doc).into_response();
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=3600"),
    );
    r
}

/// The body of `POST /api/v1/statements/find`.
#[derive(Deserialize, Default)]
pub struct FindBody {
    pub statement: Option<String>,
    pub type_sha256: Option<String>,
    pub statement_sha256: Option<String>,
    pub limit: Option<i64>,
}

/// "Has this been proved already?" Shared with MCP and the search page.
pub async fn find_statement_json(st: &AppState, b: &FindBody) -> Result<Value, ApiError> {
    let statement = b
        .statement
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let hash = b
        .type_sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let statement_hash = b
        .statement_sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if statement.is_none() && hash.is_none() && statement_hash.is_none() {
        return Err(ApiError::bad_request(
            "Give a Lean statement or a hash.",
            "Send statement (for example \"theorem t (n : ℕ) : n + 0 = n\"), statement_sha256 or type_sha256 (64 hexadecimal digits each).",
        ));
    }
    if let Some(h) = statement_hash
        && !search::is_sha256(h)
    {
        return Err(ApiError::bad_request(
            "statement_sha256 is not 64 hexadecimal digits.",
            "Send the statement hash as theorem records give it in statement_sha256.",
        ));
    }
    if let Some(h) = hash
        && !search::is_sha256(h)
    {
        return Err(ApiError::bad_request(
            "type_sha256 is not 64 hexadecimal digits.",
            "Send the SHA-256 of the exported type, as theorem records give it in type_sha256.",
        ));
    }
    if statement.is_some_and(|s| s.len() > 20_000) {
        return Err(ApiError::bad_request(
            "The statement is longer than 20,000 characters.",
            "Send only the statement, without its proof.",
        ));
    }
    let limit = b.limit.unwrap_or(10).clamp(1, 50);
    let m = search::find_statement(&st.db, statement, hash, statement_hash, limit).await?;
    Ok(statement_answer(st, &m))
}

/// What "has this been proved already?" answers, the same on the site, over REST and over MCP.
pub fn answer_text(m: &search::StatementMatches) -> String {
    if let Some(p) = &m.problem {
        return format!("This does not read as a Lean statement: {p} QED compared nothing.");
    }
    if !m.by_statement.is_empty() {
        "Yes. QED has verified a theorem with exactly this statement: the same type about the same definitions.".into()
    } else if !m.by_hash.is_empty() {
        "Yes. QED has verified a theorem with exactly this type.".into()
    } else if !m.by_shape.is_empty() {
        "Probably. QED has verified a theorem whose statement is the same once the theorem name, the names of bound variables and spellings such as Nat for ℕ are set aside. QED compared the statements as text, so compare the type hash to be sure.".into()
    } else {
        "No match. QED compared the statement as text, so this does not mean it is unproved.".into()
    }
}

fn statement_answer(st: &AppState, m: &search::StatementMatches) -> Value {
    let exact: Vec<Value> = m
        .by_statement
        .iter()
        .map(|r| (r, "statement_sha256"))
        .chain(m.by_hash.iter().map(|r| (r, "type_sha256")))
        .chain(m.by_shape.iter().map(|r| (r, "same_statement")))
        .map(|(r, how)| {
            let mut v = json!(item(st, r));
            v["match"] = json!(how);
            v
        })
        .collect();
    let similar: Vec<Value> = m
        .similar
        .iter()
        .map(|(r, score)| {
            let mut v = json!(item(st, r));
            v["match"] = json!("similar_statement");
            v["score"] = json!((score * 100.0).round() / 100.0);
            v
        })
        .collect();
    json!({
        "answer": answer_text(m),
        "parsed": m.problem.is_none(),
        "exact": exact,
        "similar": similar,
        "note": "QED matches by the statement's SHA-256 (the type and every definition it uses), then by the exported type's SHA-256, then by the statement's text once the theorem name, the names of bound variables and notation such as Nat for ℕ are set aside, then by text similarity with a score from 0 to 1. QED does not elaborate the statement. Only theorems QED verified are searched.",
    })
}

/// `POST /api/v1/statements/find`
pub async fn post_find_statement(
    State(st): State<Shared>,
    body: Result<Json<FindBody>, axum::extract::rejection::JsonRejection>,
) -> ApiResult {
    let Json(b) = body.map_err(|e| ApiError::bad_request(format!("The body is not the JSON QED expects: {}", e.body_text()), "Send {\"statement\": \"...\"} or {\"type_sha256\": \"...\"} with Content-Type: application/json."))?;
    let mut r = Json(find_statement_json(&st, &b).await?).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(r)
}

/// `GET /api/v1/statements/find?statement=…` or `?type_sha256=…`
pub async fn get_find_statement(
    State(st): State<Shared>,
    ApiQuery(b): ApiQuery<FindBody>,
) -> ApiResult {
    ok(find_statement_json(&st, &b).await?)
}
