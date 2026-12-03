//! The REST API, `/api/v1`. JSON in and out; every error is
//! `{"error": {"code", "message", "next"}}` with a status that matches the code.

use axum::Json;
use axum::extract::{MatchedPath, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use std::collections::HashMap;

use qed_core::read::{
    self, fields, kernels, log as qlog, query, registry, runs, search, stats, submissions,
    theorems, verifications,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::net::{Peer, client_ip};
use crate::pages::run::head_valid;
use crate::pisa::CheckRequest;
use crate::ratelimit::{self, Decision};
use crate::responses as r;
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
    /// Where in `q` the request failed: a character position counted from 1.
    pub at: Option<usize>,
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
    /// Where in `q` the request failed.
    pub fn at(mut self, at: Option<usize>) -> ApiError {
        self.hints.get_or_insert_default().at = at;
        self
    }
    pub fn position(&self) -> Option<usize> {
        self.hints.as_ref().and_then(|h| h.at)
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
        // The database answered: the query was too costly. Sending it again takes as long.
        if crate::metrics::is_statement_timeout(&e) {
            tracing::warn!(error = %e, "a statement was stopped at the statement timeout");
            crate::metrics::statement_timeout(crate::metrics::Surface::Api);
            return ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "timeout",
                format!(
                    "QED stopped this request: its database query took longer than {} s.",
                    crate::STATEMENT_TIMEOUT_MS / 1000
                ),
                "Narrow it: add a word to q, or a project, a field or a rarer constant in mentions. Sent again unchanged, it takes as long.",
            )
            .mcp("Narrow it: add words to query, or pass project, field or a rarer constant in mentions. Called again unchanged, it takes as long.");
        }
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
        if let Some(at) = self.position() {
            body["error"]["at"] = json!(at);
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

fn ok(v: impl Serialize) -> ApiResult {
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
pub const PARAMS: &[(&str, &[&str])] = &[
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
            Err(e) => {
                let text = e.body_text();
                // `mentions=a&mentions=b`: a list is one parameter.
                if let Some(field) = text
                    .split("duplicate field `")
                    .nth(1)
                    .and_then(|r| r.split('`').next())
                {
                    return Err(ApiError::bad_request(
                        format!("{field} is given more than once."),
                        format!(
                            "Give {field} once. For mentions and axiom, separate several names with commas: mentions=Real.sin,Real.pi."
                        ),
                    ));
                }
                Err(ApiError::bad_request(
                    format!("The query string does not parse: {text}."),
                    "Check the types: limit is a number, dates are 2026-12-01 or RFC 3339.",
                ))
            }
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
    /// What each row matched, when there were words or `mentions` or `axiom` filters.
    pub matched: HashMap<Uuid, query::Matched>,
    /// With `mentions`: listed theorems in scope whose statement constants are not recorded.
    pub mentions_unsearched: Option<i64>,
    /// The words of `q` without its qualifiers.
    pub words: String,
    /// The filters in force: the parameters and the qualifiers of `q`.
    pub filters: query::Filters,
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
    /// Constants the statement must mention, comma-separated: `Real.sin,Real.pi`.
    pub mentions: Option<String>,
    /// Axioms the theorem must rest on, comma-separated.
    pub axiom: Option<String>,
    /// MCP's `mentions`, checked item by item; REST uses `mentions`.
    #[serde(skip)]
    pub mentions_items: Option<Vec<String>>,
    /// MCP's `axiom`, checked item by item; REST uses `axiom`.
    #[serde(skip)]
    pub axiom_items: Option<Vec<String>>,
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
    "mentions",
    "axiom",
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
        "{hint}Call list_projects for every project, or search_theorems without a project."
    ))
    .suggest(near.into_iter().map(Value::String).collect()))
}

/// The filters a caller passed as parameters, before the qualifiers of `q` are added.
#[derive(Debug, Clone, Copy, Default)]
pub struct FilterParams<'a> {
    pub project: Option<&'a str>,
    pub field: Option<&'a str>,
    pub status: Option<&'a str>,
    /// Constants, each checked to be a Lean name (`query::Filters::list_param`, `list_values`).
    pub mentions: &'a [String],
    /// Axioms, each checked to be a Lean name.
    pub axiom: &'a [String],
}

/// A search as read: its words and qualifiers, the filters in force, and the project they name.
pub struct Search {
    pub parsed: query::Parsed,
    pub filters: query::Filters,
    pub project: Option<registry::Project>,
}

/// Why a search was refused.
pub enum SearchRefusal {
    Query(query::QueryError),
    /// No public project has this slug in any letter case.
    UnknownProject {
        slug: String,
        at: Option<usize>,
        near: Vec<String>,
    },
    Db(sqlx::Error),
}

impl From<sqlx::Error> for SearchRefusal {
    fn from(e: sqlx::Error) -> Self {
        SearchRefusal::Db(e)
    }
}

impl From<query::QueryError> for SearchRefusal {
    fn from(e: query::QueryError) -> Self {
        SearchRefusal::Query(e)
    }
}

impl SearchRefusal {
    /// The refusal as REST and MCP answer it: `bad_request` for a query that does not parse or
    /// names something QED does not have, `not_found` for an unknown project, as the `project`
    /// parameter always answered.
    pub fn into_api(self) -> ApiError {
        match self {
            SearchRefusal::Query(e) => {
                let near = e.did_you_mean.iter().cloned().map(Value::String).collect();
                let mut err = if e.unknown {
                    ApiError::not_found(e.message, e.next)
                } else {
                    ApiError::bad_request(e.message, e.next)
                };
                if let Some(m) = e.next_mcp {
                    err = err.mcp(m);
                }
                err.suggest(near).at(e.at)
            }
            SearchRefusal::UnknownProject { slug, at, near } => {
                let hint = match near.first() {
                    Some(n) => format!("Did you mean {n}? "),
                    None => String::new(),
                };
                ApiError::not_found(
                    format!("QED has no project {slug}{}.", query::QueryError::place(at)),
                    format!("{hint}GET /api/v1/projects lists every project with verified theorems."),
                )
                .mcp(format!(
                    "{hint}Call list_projects for every project, or search_theorems without a project."
                ))
                .suggest(near.into_iter().map(Value::String).collect())
                .at(at)
            }
            SearchRefusal::Db(e) => e.into(),
        }
    }
}

/// Read a search: the qualifiers of `q` added to the filters passed as parameters, the project
/// resolved in any letter case. The search page, REST and MCP all read searches here.
pub async fn read_search(
    st: &AppState,
    q: &str,
    p: FilterParams<'_>,
    conflict: query::Conflict,
) -> Result<Search, SearchRefusal> {
    let parsed = query::parse(q)?;
    for (key, v) in [(query::Key::Status, p.status), (query::Key::Field, p.field)] {
        if let Some(v) = v {
            query::Filters::check_param(key, v)?;
        }
    }
    let given = query::Filters {
        project: p.project.map(String::from),
        field: p.field.map(String::from),
        status: p.status.map(String::from),
        mentions: p.mentions.to_vec(),
        axioms: p.axiom.to_vec(),
        ..Default::default()
    };
    let mut filters = given.combine(&parsed, conflict)?;
    let project = match filters.project.clone() {
        Some(slug) => match registry::project_any_case(&st.db, &slug).await? {
            Some(found) => {
                filters.project = Some(found.slug.clone());
                Some(found)
            }
            None => {
                return Err(SearchRefusal::UnknownProject {
                    at: parsed.position(query::Key::Project, &slug),
                    near: registry::project_suggestions(&st.db, &slug, 3).await?,
                    slug,
                });
            }
        },
        None => None,
    };
    Ok(Search {
        parsed,
        filters,
        project,
    })
}

/// When a search with `mentions` or `axiom` found nothing: the error that names the constant or
/// axiom no listed theorem has, if one is the reason. A constant is named only when QED holds the
/// statement constants of every listed theorem in scope; otherwise the empty answer stands, with
/// `mentions_unsearched` saying how many it could not look at.
pub async fn unknown_name(
    st: &AppState,
    search: &Search,
) -> Result<Option<query::QueryError>, sqlx::Error> {
    if !search.filters.reads_declarations() {
        return Ok(None);
    }
    let unsearched = if search.filters.mentions.is_empty() {
        0
    } else {
        query::unsearched(&st.db, None).await?
    };
    let Some((key, name)) = query::unknown_name(&st.db, &search.filters, unsearched).await? else {
        return Ok(None);
    };
    Ok(Some(query::QueryError::unknown_name(
        key,
        &name,
        Some(&search.parsed),
    )))
}

/// The longest `q` the API takes, in characters; the search page keeps the first 300 as well.
pub const MAX_Q_CHARS: usize = 300;

/// The `mentions` and `axiom` lists of a request: MCP's items, or REST's comma-separated text.
fn request_lists(req: &ListRequest) -> Result<(Vec<String>, Vec<String>), ApiError> {
    let read = |items: &Option<Vec<String>>, text: &Option<String>, key| match items {
        Some(items) => query::Filters::list_values(key, items.iter().map(String::as_str)),
        None => match some(text) {
            Some(t) => query::Filters::list_param(key, t),
            None => Ok(vec![]),
        },
    };
    let lists = read(&req.mentions_items, &req.mentions, query::Key::Mentions)
        .and_then(|m| read(&req.axiom_items, &req.axiom, query::Key::Axiom).map(|a| (m, a)));
    lists.map_err(|e| SearchRefusal::Query(e).into_api())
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
    let n = q.chars().count();
    if n > MAX_Q_CHARS {
        return Err(ApiError::bad_request(
            format!("q is {n} characters long; the most is {MAX_Q_CHARS}."),
            "Shorten q: a Lean name, a few words, and qualifiers. Pass long lists of constants in mentions.",
        ));
    }
    let (mentions, axioms) = request_lists(req)?;
    let params = FilterParams {
        project: some(&req.project),
        field,
        status: some(&req.status),
        mentions: &mentions,
        axiom: &axioms,
    };
    let search = read_search(st, &q, params, query::Conflict::Refuse)
        .await
        .map_err(SearchRefusal::into_api)?;
    let mut filters = search.filters.clone();
    filters.first_verified_after = first_verified_after;
    filters.verified_after = verified_after;
    let words = search.parsed.words.clone();
    let cursor = some(&req.cursor);
    let mentions_unsearched = if filters.mentions.is_empty() {
        None
    } else {
        Some(query::unsearched(&st.db, filters.project.as_deref()).await?)
    };
    let page = if !words.is_empty() && sort.is_none() {
        let after = match cursor_decode(cursor, 's')? {
            Some(k) => Some(search::SearchKey::decode(&k).ok_or_else(bad_cursor)?),
            None => None,
        };
        let r = search::search(&st.db, &words, &filters, after, limit).await?;
        TheoremPage {
            total: Some(r.total),
            capped: r.capped,
            partial: r.partial,
            sort: None,
            next_cursor: r.next.map(|k| cursor_encode('s', &k.encode())),
            rows: r.rows,
            matched: r.matched,
            mentions_unsearched,
            words: words.clone(),
            filters: filters.clone(),
        }
    } else {
        if !words.is_empty() {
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
        let page = theorems::date_page_of(&st.db, &filters, sort, after, limit + 1).await?;
        let more = page.rows.len() as i64 > limit;
        let resume = page.resume;
        let rows: Vec<_> = page.rows.into_iter().take(limit as usize).collect();
        let dated = first_verified_after.is_some() || verified_after.is_some();
        let narrowed = dated || filters.reads_declarations() || filters.status.is_some();
        let total = match (&search.project, &filters.field, narrowed) {
            (Some(p), None, false) => Some(p.theorems),
            (None, Some(f), false) => Some(stats::field(&st.db, f).await?),
            (None, None, false) => st.counts().await.ok().map(|c| c.verified + c.conditional),
            _ => None,
        };
        let matched = if filters.reads_declarations() {
            let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
            query::explain(&st.db, &ids, &[], &filters).await?
        } else {
            HashMap::new()
        };
        TheoremPage {
            // A walk that read its whole stretch without filling the page reads on from where it
            // stopped: the list continues even when this page is short or empty.
            next_cursor: if more {
                rows.last()
                    .and_then(|r| theorems::RecentKey::of(r, sort))
                    .map(|k| cursor_encode(kind, &k.encode()))
            } else {
                resume.map(|k| cursor_encode(kind, &k.encode()))
            },
            rows,
            total,
            capped: false,
            partial: false,
            sort: Some(sort),
            matched,
            mentions_unsearched,
            words: words.clone(),
            filters: filters.clone(),
        }
    };
    if page.rows.is_empty()
        && cursor.is_none()
        && page.next_cursor.is_none()
        && let Some(e) = unknown_name(st, &search).await?
    {
        return Err(SearchRefusal::Query(e).into_api());
    }
    Ok(page)
}

fn bad_cursor() -> ApiError {
    ApiError::bad_request(
        "The cursor is not one QED gave out.",
        "Pass back next_cursor exactly, or leave cursor out to start again.",
    )
}

/// What a result matched, as REST and MCP give it.
pub fn matched_by(m: &query::Matched) -> r::MatchedBy {
    r::MatchedBy {
        name: m.name.map(query::NameMatch::as_str),
        words: m
            .words
            .iter()
            .map(|w| r::WordMatched {
                word: w.word.clone(),
                r#in: w.r#in.clone(),
            })
            .collect(),
        mentions: m.mentions.clone(),
        axioms: m.axioms.clone(),
    }
}

/// The JSON of a page, the same over REST and MCP.
pub fn page_json(st: &AppState, page: &TheoremPage) -> r::TheoremList {
    r::TheoremList {
        items: page
            .rows
            .iter()
            .map(|x| {
                let mut i = item(st, x);
                i.matched_by = page.matched.get(&x.id).map(matched_by);
                i
            })
            .collect(),
        total: page.total,
        total_is_lower_bound: page.capped,
        order: match page.sort {
            None => "relevance",
            Some(s) => s.as_str(),
        },
        matched: page.sort.is_none().then_some(if page.partial {
            "some words"
        } else {
            "every word"
        }),
        next_cursor: page.next_cursor.clone(),
        similar_in_meaning: None,
        note: None,
        mentions_unsearched: page.mentions_unsearched,
    }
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

/// A theorem as every list, search and lookup over REST and MCP returns it.
#[derive(Serialize, JsonSchema)]
pub struct TheoremItem {
    pub project: String,
    pub name: String,
    /// `{project}/{name}`: the stable id of the theorem.
    pub slug: String,
    pub url: String,
    pub api_url: String,
    #[schemars(extend("enum" = ["verified", "conditional", "failed", "pending", "incomplete", "unchecked"]))]
    pub status: String,
    /// The declaration as Lean checked it: `theorem Name binders : type`. For a disproof, the
    /// solution's theorem, which states the negation of `name`'s statement.
    pub statement: String,
    /// `disproof`: QED verified that the statement `name` refers to does not hold, and
    /// `statement` is its negation. Report it as "a disproof of {name}", never as {name} verified.
    /// `proof` (a pair) or null (a project's theorem): the record proves `statement`.
    #[schemars(extend("enum" = ["proof", "disproof", null]))]
    pub polarity: Option<String>,
    pub module: Option<String>,
    /// When QED first verified it.
    pub first_verified_at: Option<String>,
    /// When QED last ran it.
    pub last_verified_at: Option<String>,
    /// Counted kernels that accepted it, of `kernels`.
    pub kernels_accepted: usize,
    /// Kernels whose verdict counts for its Lean version.
    pub kernels: usize,
    /// Advisory kernels that also ran: recorded, never deciding.
    pub kernels_advisory: usize,
    /// Axioms beyond propext, Classical.choice and Quot.sound; empty for a verified theorem.
    pub nonstandard_axioms: Vec<String>,
    /// The run behind the status.
    pub verification: Option<VerificationRef>,
    /// One sentence to report: what QED verified and when. For a disproof it says "a disproof of
    /// {name}", never that {name} was verified; for a conditional theorem it names the axioms.
    pub summary: String,
    /// In a search, or a list narrowed by `mentions` or `axiom`: what this theorem matched.
    /// Null in other lists and in `find_statement`, whose items say how they matched in `match`.
    pub matched_by: Option<r::MatchedBy>,
}

/// A run another record points to.
#[derive(Serialize, JsonSchema)]
pub struct VerificationRef {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub id: Uuid,
    pub url: String,
    pub api_url: String,
}

/// A theorem another record points to.
#[derive(Serialize, JsonSchema)]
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
    let tally = kernels::tally(&ks);
    let at = theorem_ref(st, &r.project_slug, &r.name);
    let nonstandard: Vec<String> = r
        .axioms
        .iter()
        .flatten()
        .filter(|a| !read::is_standard_axiom(a))
        .cloned()
        .collect();
    TheoremItem {
        project: at.project,
        name: at.name,
        slug: r.slug.clone(),
        url: at.url,
        api_url: at.api_url,
        status: r.status.clone(),
        statement: crate::render::record_statement(
            r.kind.as_deref().unwrap_or("theorem"),
            &r.name,
            r.declaration_name.as_deref(),
            r.type_text.as_deref().unwrap_or(""),
            r.polarity.as_deref(),
        ),
        polarity: r.polarity.clone(),
        module: r.module.clone(),
        first_verified_at: r.first_verified_at.as_ref().map(util::rfc3339),
        last_verified_at: r.last_verified_at.as_ref().map(util::rfc3339),
        kernels_accepted: tally.accepted,
        kernels: tally.counted,
        kernels_advisory: tally.advisory,
        nonstandard_axioms: nonstandard.clone(),
        verification: r.verification_id.map(|v| verification_ref(st, v)),
        summary: crate::render::record_summary(
            &r.name,
            &r.status,
            r.polarity.as_deref(),
            &util::day_opt(&r.last_verified_at),
            &nonstandard,
        ),
        matched_by: None,
    }
}

/// `GET /api/v1/theorems`
pub async fn list_theorems(
    State(st): State<Shared>,
    ApiQuery(q): ApiQuery<ListRequest>,
) -> ApiResult {
    let page = theorem_page(&st, &q, 20).await?;
    let mut out = page_json(&st, &page);
    if q.cursor.is_none() && page.words.trim().len() >= 3 && st.pisa.configured() {
        out.similar_in_meaning =
            Some(similar_in_meaning(&st, &page.words, &page.filters, &page.rows).await?);
    }
    ok(out)
}

/// Theorems PISA's search by meaning finds for `q` that the ranked page does not already hold,
/// narrowed by the same filters. Empty when PISA does not answer.
pub async fn similar_in_meaning(
    st: &AppState,
    q: &str,
    filters: &query::Filters,
    shown: &[theorems::TheoremRow],
) -> Result<Vec<r::MatchedItem>, ApiError> {
    let Ok(hits) = st.pisa.search(q, 10).await else {
        return Ok(vec![]);
    };
    let names: Vec<String> = hits
        .into_iter()
        .map(|h| h.name)
        .filter(|n| !shown.iter().any(|x| &x.name == n))
        .collect();
    Ok(search::by_exact_names(&st.db, &names, filters)
        .await?
        .iter()
        .take(5)
        .map(|x| r::MatchedItem {
            item: item(st, x),
            how: "similar_in_meaning",
            score: None,
        })
        .collect())
}

/// The full JSON of a theorem, shared with MCP.
pub async fn theorem_json(
    st: &AppState,
    project: &str,
    name: &str,
) -> Result<r::TheoremRecord, ApiError> {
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
    let tally = kernels::tally(&ks);
    let disproof = read::is_disproof(t.polarity.as_deref());
    let uses = t.uses.clone().unwrap_or_default();
    let deps = theorems::by_names(&st.db, &uses, t.project_id).await?;
    let (dependents, dep_total) = theorems::dependents(&st.db, &t.name, 50).await?;
    let runs = theorems::runs(
        &st.db,
        t.project_id,
        &t.name,
        t.verification_id,
        t.kind.as_deref() == Some("pair") || t.polarity.is_some(),
    )
    .await?;
    let axioms = t.axioms.clone().unwrap_or_default();
    let kind = t.kind.clone().unwrap_or_else(|| "theorem".into());
    let at = theorem_ref(st, &t.project_slug, &t.name);
    let (doi, reviews) = match &t.statement_sha256 {
        Some(h) if listed => (
            read::trust::theorem_doi(&st.db, t.id, h).await?,
            read::trust::model_reviews(&st.db, t.id, h).await?,
        ),
        _ => (None, vec![]),
    };
    let note = match t.status.as_str() {
        "verified" | "conditional" if disproof => format!(
            "This is a disproof of {}: QED checked the solution's theorem, which states the negation of {}'s statement, as `statement` shows. It did not check whether any statement means what its authors or any informal text say.",
            t.name, t.name
        ),
        "verified" | "conditional" => {
            "QED checked this Lean statement. It did not check whether the statement means what its authors or any informal text say.".to_string()
        }
        "failed" => match (&t.last_verified_at, &t.finished_at) {
            (Some(passed), Some(failed)) if t.first_verified_at.is_some() => format!(
                "QED verified this theorem on {}. A re-check of the same source in the same environment on {} did not pass, so QED no longer lists it. The run says which step failed.",
                util::rfc3339(passed),
                util::rfc3339(failed)
            ),
            _ => "QED's latest run of this theorem did not pass, so it is not listed. The run says which step failed.".to_string(),
        },
        "incomplete" => "The proof uses sorry, so QED does not list this theorem.".to_string(),
        "unchecked" => {
            "Fewer kernels accepted this theorem than QED's listing rule needs (docs/verification.md), so it is not listed. The run shows each kernel's verdict.".to_string()
        }
        _ => "QED has not finished a run of this theorem, so it is not listed.".to_string(),
    };
    let pair_file = |up: &Value, key: &str| -> Option<r::PairFile> {
        let p = up.get(key).and_then(|p| p.as_str())?;
        Some(r::PairFile {
            path: p.to_string(),
            url: match (t.repository(), t.commit()) {
                (Some(repo), Some(c)) => util::source_url(&repo, &c, p, None),
                _ => None,
            },
        })
    };
    Ok(r::TheoremRecord {
        project: at.project,
        name: at.name,
        slug: t.slug.clone(),
        url: at.url,
        api_url: at.api_url,
        status: t.status.clone(),
        statement: crate::render::record_statement(
            &kind,
            &t.name,
            t.declaration_name.as_deref(),
            t.type_text.as_deref().unwrap_or(""),
            t.polarity.as_deref(),
        ),
        polarity: t.polarity.clone(),
        module: t.module.clone(),
        first_verified_at: t.first_verified_at.as_ref().map(util::rfc3339),
        last_verified_at: t.last_verified_at.as_ref().map(util::rfc3339),
        kernels_accepted: tally.accepted,
        kernels: tally.counted,
        kernels_advisory: tally.advisory,
        nonstandard_axioms: axioms
            .iter()
            .filter(|a| !read::is_standard_axiom(a))
            .cloned()
            .collect(),
        verification: t.verification_id.map(|id| r::VerificationSummary {
            id,
            url: st.cfg.url(&format!("/v/{id}")),
            api_url: st.cfg.url(&format!("/api/v1/verifications/{id}")),
            result: t.verification_result.clone(),
            finished_at: t.finished_at.as_ref().map(util::rfc3339),
            attestation_sha256: t.attestation_sha256.clone(),
            log_seq: t.log_seq,
            fixture: t.fixture.unwrap_or(false),
        }),
        listed,
        summary: crate::render::record_summary(
            &t.name,
            &t.status,
            t.polarity.as_deref(),
            &util::day_opt(&t.last_verified_at),
            &axioms
                .iter()
                .filter(|a| !read::is_standard_axiom(a))
                .cloned()
                .collect::<Vec<_>>(),
        ),
        note,
        doi_url: doi.as_ref().map(|d| format!("https://doi.org/{d}")),
        doi,
        model_reviews: model_reviews_json(&reviews),
        kind,
        type_sha256: t.type_sha256.clone(),
        statement_sha256: t.statement_sha256.clone(),
        title: t.title.clone(),
        docstring: t.docstring.clone(),
        docstring_is_authors: true,
        file: t
            .file
            .clone()
            .or_else(|| t.module.as_deref().map(util::module_file)),
        line: t.line,
        source_url: match (&t.repository(), &t.commit(), &t.module) {
            (Some(r), Some(c), Some(m)) => util::source_url(
                r,
                c,
                &t.file.clone().unwrap_or_else(|| util::module_file(m)),
                t.line,
            ),
            _ => None,
        },
        axioms,
        kernel_verdicts: ks.iter().map(r::KernelVerdict::of).collect(),
        environment: r::Environment {
            id: t.environment_id.clone(),
            toolchain: t.toolchain.clone(),
            packages: t.packages.clone(),
            image_digest: t.image_digest.clone(),
            verifier: t.verifier_version.clone(),
        },
        commit: t.commit(),
        pair_files: t.candidate_upstream.as_ref().map(|up| r::PairFiles {
            statement: pair_file(up, "statement_path"),
            proof: pair_file(up, "proof_path"),
        }),
        use_it: listed.then(|| use_json(&t)),
        credit: t.candidate_credit.as_ref().map(|c| r::Credit {
            as_recorded_by_repository: c.clone(),
            note: "The repository's own record. QED did not check it.",
        }),
        project_info: r::ProjectInfo {
            slug: t.project_slug.clone(),
            name: t.project_name.clone(),
            repository: t.repository(),
            homepage: t.project_homepage.clone(),
            licence: t.project_licence.clone(),
            url: st.cfg.url(&format!("/p/{}", util::seg(&t.project_slug))),
        },
        source: r::SourceInfo {
            id: t.source_id.clone(),
            name: t.source_name.clone(),
            url: t.source_url.clone(),
            licence: t.source_licence.clone(),
        },
        uses_listed: deps
            .iter()
            .filter(|d| d.name != t.name)
            .map(|d| theorem_ref(st, &d.project_slug, &d.name))
            .collect(),
        uses,
        used_by: r::UsedBy {
            total: dep_total,
            total_is_lower_bound: dep_total >= theorems::DEPENDENTS_CAP,
            items: dependents
                .iter()
                .map(|d| theorem_ref(st, &d.project_slug, &d.name))
                .collect(),
        },
        runs: runs
            .iter()
            .map(|x| r::TheoremRun {
                verification: verification_ref(st, x.verification_id),
                result: x.result.clone(),
                finished_at: util::rfc3339(&x.finished_at),
                toolchain: x.toolchain.clone(),
                environment: x.environment_id.clone(),
                log_seq: x.log_seq,
                fixture: x.fixture,
                kernels: kernels::from_json(&x.kernels)
                    .iter()
                    .map(|k| r::KernelBrief {
                        name: k.name.clone(),
                        verdict: k.verdict,
                        counts: k.counts,
                    })
                    .collect(),
            })
            .collect(),
        badge: st.cfg.url(&format!(
            "/badge/{}/{}.svg",
            util::seg(&t.project_slug),
            util::seg(&t.name)
        )),
    })
}

/// A listed theorem's `use`: the lines its page shows under "Use it" (`crate::lake`).
fn use_json(t: &theorems::TheoremDetail) -> r::UseIt {
    use crate::lake::NoRequire;
    let u = crate::lake::for_theorem(t);
    let mut note = match u.no_require {
        None => "Put lean_toolchain in your project's lean-toolchain file first. Then add require_toml at the end of lakefile.toml, or require_lean to lakefile.lean, and remove any other entry that requires package: Lake uses the last one it reads. Run update in the project's directory. Write import in a Lean file; check prints the statement.".to_string(),
        Some(NoRequire::Pair) => "This record is a challenge and a solution checked against each other. Their files are not a Lean library, so no project can require them. pair_files or the run's files hold them.".to_string(),
        Some(NoRequire::NoRepository) => "QED has no repository address for this project, so require_toml, require_lean and update are null.".to_string(),
        Some(NoRequire::NoCommit) => "QED has no commit for this record, so require_toml, require_lean and update are null.".to_string(),
        Some(NoRequire::NoPackage) => "The run behind this record has no Lake package name: it ran before QED recorded one, or QED could not read the name from the project's lakefile. QED does not guess it, so require_toml, require_lean and update are null. The name is the `name` in lakefile.toml, or the name after `package` in lakefile.lean, at the commit in `commit`.".to_string(),
    };
    if let Some(why) = u.missing_lines() {
        note.push(' ');
        note.push_str(why);
    }
    r::UseIt {
        library: !u.pair(),
        package: u.package,
        require_toml: u.require_toml,
        require_lean: u.require_lean,
        update: u.update,
        import: u.import,
        check: u.check,
        lean_toolchain: u.lean_toolchain,
        note,
    }
}

/// Model reviews as theorem records carry them: beside `status`, never part of it (ADR 0001).
pub fn model_reviews_json(reviews: &[read::trust::ModelReview]) -> r::ModelReviews {
    r::ModelReviews {
        note: "Opinions of language models on whether the Lean statement matches its authors' description. They are not checks: the status does not depend on them, and QED does not vouch for them.",
        agree: read::trust::agree(reviews),
        items: reviews
            .iter()
            .map(|x| r::ModelReview {
                provider: x.provider.clone(),
                model: x.model.clone(),
                model_version: x.model_version.clone(),
                prompt_version: x.prompt_version.clone(),
                date: util::rfc3339(&x.completed_at),
                faithful: x.faithful.clone(),
                says: x.says(),
                summary: x.summary(),
                issues: x
                    .output
                    .get("issues")
                    .cloned()
                    .unwrap_or(Value::Array(vec![])),
            })
            .collect(),
    }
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

/// The full JSON of a verification, or of a run QED has not sealed yet, shared with MCP.
pub async fn verification_json(st: &AppState, id: &str) -> Result<r::VerificationRecord, ApiError> {
    let v = verification_or_run(st, id).await?;
    let sealed = !v.attestation_sha256.is_empty();
    let steps = runs::steps(&st.db, v.id, &v.attestation).await?;
    let head = match v.log_seq {
        Some(s) => qlog::head_covering(&st.db, s).await?,
        None => None,
    };
    let witnesses = runs::witnesses(&st.db, v.id).await?;
    let ks = kernels::from_json(&v.kernels);
    Ok(r::VerificationRecord {
        id: v.id,
        url: st.cfg.url(&format!("/v/{}", v.id)),
        result: v.result.clone(),
        reason: v.reason.clone(),
        fixture: v.fixture,
        started_at: util::rfc3339(&v.started_at),
        finished_at: util::rfc3339(&v.finished_at),
        verifier: v.verifier_version.clone(),
        subject: r::Subject {
            project: v.project_slug.clone(),
            commit: v.commit.clone(),
            candidate: v.candidate_external_id.clone(),
            kind: v.candidate_kind.clone().unwrap_or_else(|| {
                if v.build_id.is_some() {
                    "build".into()
                } else {
                    "pair".into()
                }
            }),
        },
        environment: r::Environment {
            id: v.environment_id.clone(),
            toolchain: v.toolchain.clone(),
            packages: v.packages.clone(),
            image_digest: v.image_digest.clone(),
            verifier: None,
        },
        kernels: ks.iter().map(r::KernelVerdict::of).collect(),
        steps: steps
            .iter()
            .map(|s| r::Step {
                index: s.index,
                key: s.key.clone(),
                name: s.name.clone(),
                status: s.status,
                exit_code: s.exit_code,
                seconds: s.seconds,
                started_at: s.started_at.clone(),
                finished_at: s.finished_at.clone(),
                image_digest: s.image_digest.clone(),
                command: s.command.clone(),
                outputs: s.outputs.iter().cloned().collect(),
                log_truncated: s.log_truncated,
                log_sha256: s.log_sha256.clone(),
                log_url: st.cfg.url(&format!(
                    "/api/v1/verifications/{}/steps/{}/log",
                    v.id, s.index
                )),
            })
            .collect(),
        declarations: v.declarations,
        attestation_sha256: v.attestation_sha256.clone(),
        attestation: v.attestation.clone(),
        log: r::LogPosition {
            seq: v.log_seq,
            entry_sha256: v.entry_sha256.clone(),
            prev: v.prev.clone(),
        },
        head: head.as_ref().map(|h| head_json(st, h)),
        witnesses: witnesses
            .iter()
            .map(|w| r::WitnessSummary {
                name: w.witness_name.clone(),
                key_fingerprint: w.key_fingerprint.clone(),
                signature_valid: w.signature_valid,
                qed_operated: w.qed_operated,
                result: w.result.clone(),
                agreement: w.agreement.clone(),
            })
            .collect(),
        files: if sealed { run_files(st, &v) } else { vec![] },
        sealed,
        poll_after_seconds: (v.result == "running").then_some(15),
    })
}

/// A public verification by id, a run that has been sealed since its id was handed out (as its
/// verification), or a run QED has not sealed yet: running, or left by a worker that stopped.
async fn verification_or_run(
    st: &AppState,
    id: &str,
) -> Result<verifications::Verification, ApiError> {
    match sealed_verification(st, id).await {
        Err(e) if e.code == "not_found" => {
            let Ok(uuid) = Uuid::parse_str(id) else {
                return Err(e);
            };
            if let Some(sealed) = verifications::of_run(&st.db, uuid).await?
                && let Some(v) = verifications::get(&st.db, sealed).await?
            {
                return Ok(v);
            }
            verifications::unsealed_run(&st.db, uuid).await?.ok_or(e)
        }
        other => other,
    }
}

/// A public, sealed verification by id, with errors for people and agents.
async fn sealed_verification(
    st: &AppState,
    id: &str,
) -> Result<verifications::Verification, ApiError> {
    let uuid = Uuid::parse_str(id).map_err(|_| {
        ApiError::bad_request(
            format!("{id} is not a verification id."),
            "Verification ids are UUIDs. A theorem's record names its verification.",
        )
        .mcp("Pass the verification.id that get_theorem or search_theorems returned.")
    })?;
    verifications::get(&st.db, uuid).await?.ok_or_else(|| {
        ApiError::not_found(
            format!("QED has no verification {id}."),
            "GET /api/v1/log/entries lists every sealed verification.",
        )
        .mcp("Call get_theorem; its verification.id names the run behind the theorem.")
    })
}

/// The files QED serves for a run: what a witness needs to repeat it, and a submitted pair's
/// sources.
pub fn run_files(st: &AppState, v: &verifications::Verification) -> Vec<r::RunFile> {
    let url = |name: &str| {
        st.cfg
            .url(&format!("/api/v1/verifications/{}/files/{name}", v.id))
    };
    let mut out = Vec::new();
    if spec_of(v).is_some() {
        out.push(r::RunFile {
            name: "spec.json".into(),
            url: url("spec.json"),
            about: "What the run checked, exactly as QED's worker read it: qed-verify witness run --spec spec.json.",
        });
    }
    if environment_of(v).is_some() {
        out.push(r::RunFile {
            name: "environment.json".into(),
            url: url("environment.json"),
            about: "The environment the run used, as its attestation records it: toolchain, packages, images, tools, and each kernel's command, version and binary hash. Your env.json names where these are on your machine.",
        });
    }
    if let Some(files) = v
        .candidate_payload
        .as_ref()
        .and_then(|p| p.get("files"))
        .and_then(|f| f.as_object())
    {
        for name in files.keys() {
            out.push(r::RunFile {
                name: name.clone(),
                url: url(name),
                about: "A file of the submitted pair.",
            });
        }
    }
    out
}

/// The spec a run checked, as the worker read it from the candidate.
fn spec_of(v: &verifications::Verification) -> Option<Value> {
    v.candidate_payload
        .as_ref()
        .and_then(|p| p.get("spec"))
        .filter(|s| s.is_object())
        .cloned()
}

/// The environment a run used, as its attestation records it: the environment record, and each
/// kernel and comparator step as it ran (command, version, binary hash, whether it counted). The
/// `environments` row is not read: an environment id keeps its name when its kernels change.
fn environment_of(v: &verifications::Verification) -> Option<Value> {
    let env = v.attestation.get("environment").filter(|e| e.is_object())?;
    let mut env = env.clone();
    let steps: Vec<&Value> = v
        .attestation
        .get("steps")
        .and_then(|s| s.as_array())
        .map(|s| s.iter().collect())
        .unwrap_or_default();
    let ran = |prefix: &str| -> Vec<Value> {
        steps
            .iter()
            .filter_map(|s| {
                let step = s.get("name")?.as_str()?;
                let name = step.strip_prefix(prefix)?;
                let out = s.get("outputs").cloned().unwrap_or(Value::Null);
                Some(json!({
                    "name": name,
                    "step": step,
                    "command": s.get("command"),
                    "image": s.get("image"),
                    "counts": s.get("counts").and_then(|c| c.as_bool()).unwrap_or(true),
                    "version": out.get("version"),
                    "from": out.get("from"),
                    "binary_sha256": out.get("binary_sha256"),
                    "input": out.get("input"),
                    "family": out.get("family"),
                }))
            })
            .collect()
    };
    if let Some(o) = env.as_object_mut() {
        o.insert("kernels".into(), Value::Array(ran("kernel:")));
        let comparator = ran("compare:");
        if !comparator.is_empty() {
            o.insert("comparators".into(), Value::Array(comparator));
        }
        o.insert(
            "note".into(),
            json!("The environment of this QED run, as its sealed attestation records it: the environment record, and each kernel as it ran, with its command, version and the SHA-256 of its binary. qed-verify reads an env.json that names where the toolchain, packages, exporter and kernels are on the machine that runs it. Use these versions, or run inside the verify image in images."),
        );
    }
    Some(env)
}

pub fn head_json(st: &AppState, h: &qlog::Head) -> r::LogHead {
    r::LogHead {
        seq: h.seq,
        head: h.head.clone(),
        key_id: h.key_id.clone(),
        signature: signature_b64(&h.signature),
        signature_base64: signature_b64(&h.signature),
        signed_message: h.message(),
        signature_valid: head_valid(st, h),
        created_at: h.created_at.clone(),
        rekor: h.rekor.as_ref().map(|x| r::Rekor {
            log_index: x.log_index,
            uuid: x.uuid.clone(),
            integrated_time: x.integrated_time,
            url: x.url.clone().unwrap_or_else(|| {
                format!("https://search.sigstore.dev/?logIndex={}", x.log_index)
            }),
        }),
        public_key_url: st.cfg.url(&crate::pages::log::key_path(&h.key_id)),
    }
}

/// A head signature in base64, whatever encoding it was stored in.
fn signature_b64(stored: &str) -> String {
    crate::pages::run::signature_bytes(stored)
        .map(|b| base64::engine::general_purpose::STANDARD.encode(b))
        .unwrap_or_else(|| stored.to_string())
}

/// `GET /api/v1/verifications/{id}`
pub async fn get_verification(State(st): State<Shared>, Path(id): Path<String>) -> ApiResult {
    ok(verification_json(&st, &id).await?)
}

/// One step's log as text, and whether it was cut. Shared with MCP.
pub async fn step_log_text(st: &AppState, id: &str, n: usize) -> Result<(String, bool), ApiError> {
    let v = verification_or_run(st, id).await?;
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

/// `GET /api/v1/verifications/{id}/files/{name}`: what a witness needs to repeat a run
/// (`spec.json`, `environment.json`), or a submitted pair's challenge or solution.
pub async fn get_file(
    State(st): State<Shared>,
    Path((id, name)): Path<(String, String)>,
) -> ApiResult {
    let (text, json) = run_file(&st, &id, &name).await?;
    let kind = if json {
        "application/json"
    } else {
        "text/plain; charset=utf-8"
    };
    let mut r = ([(header::CONTENT_TYPE, kind)], text).into_response();
    if let Ok(v) = HeaderValue::from_str(&format!("inline; filename=\"{name}\"")) {
        r.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(r)
}

/// A file of a run as text, and whether it is JSON. Shared with MCP.
pub async fn run_file(st: &AppState, id: &str, name: &str) -> Result<(String, bool), ApiError> {
    let v = sealed_verification(st, id).await?;
    let json_file = |value: Option<Value>| {
        value.map(|x| {
            (
                serde_json::to_string_pretty(&x).unwrap_or_default() + "\n",
                true,
            )
        })
    };
    let found = match name {
        "spec.json" => json_file(spec_of(&v)),
        "environment.json" => json_file(environment_of(&v)),
        _ => v
            .candidate_payload
            .as_ref()
            .and_then(|p| p.get("files"))
            .and_then(|f| f.get(name))
            .and_then(|x| x.as_str())
            .map(|t| (t.to_string(), false)),
    };
    found.ok_or_else(|| {
        let names: Vec<String> = run_files(st, &v).into_iter().map(|f| f.name).collect();
        ApiError::not_found(
            format!("Verification {id} has no file {name}."),
            if names.is_empty() {
                "This run keeps no files. A build's sources are in its repository at the verified commit.".to_string()
            } else {
                format!("Its files are: {}.", names.join(", "))
            },
        )
        .mcp(if names.is_empty() {
            "get_verification lists a run's files in files.".to_string()
        } else {
            format!("Call get_run_file with one of: {}.", names.join(", "))
        })
    })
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
    ok(entries_json(&st, q.after.unwrap_or(0), limit).await?)
}

/// Log entries after a position, oldest first. Shared with MCP.
pub async fn entries_json(
    st: &AppState,
    after: i64,
    limit: i64,
) -> Result<r::LogEntryPage, ApiError> {
    let es = qlog::entries_after(&st.db, after, limit).await?;
    let next = (es.len() as i64 == limit)
        .then(|| es.last().map(|e| e.seq))
        .flatten();
    Ok(r::LogEntryPage {
        entries: es.iter().map(entry_json).collect(),
        next_after: next,
        hash: "entry_sha256 = SHA-256 of the JSON {\"attestation_sha256\":…,\"prev\":…,\"seq\":…} with sorted keys and no whitespace. Each entry's prev is the entry_sha256 of the entry before it.",
    })
}

pub fn entry_json(e: &qlog::Entry) -> r::LogEntry {
    r::LogEntry {
        seq: e.seq,
        prev: e.prev.clone(),
        attestation_sha256: e.attestation_sha256.clone(),
        entry_sha256: e.entry_sha256.clone(),
        verification_id: e.verification_id,
        result: e.result.clone(),
        logged_at: util::rfc3339(&e.created_at),
        fixture: e.fixture,
    }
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
    ok(sources_json(&st).await?)
}

pub async fn sources_json(st: &AppState) -> Result<r::SourceList, ApiError> {
    Ok(r::SourceList {
        items: registry::sources(&st.db)
            .await?
            .iter()
            .map(|s| source_json(st, s))
            .collect(),
    })
}

fn source_json(st: &AppState, s: &registry::Source) -> r::Source {
    r::Source {
        id: s.id.clone(),
        name: s.name.clone(),
        kind: s.kind.clone(),
        url: s.url.clone(),
        licence: s.licence.clone(),
        description: s.description.clone(),
        verified_theorems: s.theorems,
        projects: s.projects,
        candidates: r::CandidateCounts {
            total: s.candidates,
            waiting: s.candidates_pending,
            verified: s.candidates_verified,
            not_passed: s.candidates_failed,
        },
        last_verified_at: s.last_verified_at.as_ref().map(util::rfc3339),
        page: st.cfg.url(&format!("/s/{}", util::seg(&s.id))),
    }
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

pub fn project_json(st: &AppState, p: &registry::Project) -> r::Project {
    r::Project {
        slug: p.slug.clone(),
        name: p.name.clone(),
        source: p.source_id.clone(),
        repository: p.repo_url.clone(),
        homepage: p.homepage.clone(),
        licence: p.licence.clone(),
        description: p.description.clone(),
        verified_theorems: p.theorems,
        conditional: p.conditional,
        latest_commit: p.latest_commit.clone(),
        latest_toolchain: p.latest_toolchain.clone(),
        last_verified_at: p.last_verified_at.as_ref().map(util::rfc3339),
        page: st.cfg.url(&format!("/p/{}", util::seg(&p.slug))),
        theorems_url: st
            .cfg
            .url(&format!("/api/v1/theorems?project={}", util::q(&p.slug))),
    }
}

/// Every project with verified theorems. Shared with MCP.
pub async fn projects_json(st: &AppState) -> Result<r::ProjectList, ApiError> {
    let ps = registry::projects(&st.db, None).await?;
    Ok(r::ProjectList {
        items: ps.iter().map(|p| project_json(st, p)).collect(),
    })
}

/// `GET /api/v1/projects`
pub async fn list_projects(State(st): State<Shared>) -> ApiResult {
    ok(projects_json(&st).await?)
}

/// `GET /api/v1/projects/{slug}`
pub async fn get_project(State(st): State<Shared>, Path(slug): Path<String>) -> ApiResult {
    ok(project_json(&st, &resolve_project(&st, &slug).await?))
}

/// Every field and area with its count. Shared with MCP.
pub async fn fields_json(st: &AppState) -> Result<r::FieldList, ApiError> {
    let fc = registry::field_counts(&st.db).await?;
    let count = |id: &str| -> i64 { qed_core::read::stats::count_in(&fc, id) };
    Ok(r::FieldList {
        items: fields::FIELDS
            .iter()
            .map(|f| r::Field {
                id: f.id,
                name: f.name,
                parent: if f.is_top() { None } else { Some(f.top()) },
                verified_theorems: count(f.id),
                page: st.cfg.url(&format!("/f/{}", f.id)),
            })
            .collect(),
    })
}

/// `GET /api/v1/fields`
pub async fn list_fields(State(st): State<Shared>) -> ApiResult {
    ok(fields_json(&st).await?)
}

/// The body of `POST /api/v1/submissions`: a public repository at a full commit hash.
#[derive(Deserialize, JsonSchema)]
pub struct SubmissionBody {
    #[schemars(required, extend("enum" = ["repository"]))]
    pub kind: Option<String>,
    /// An https URL on github.com, gitlab.com, codeberg.org, git.sr.ht or bitbucket.org.
    #[schemars(required, extend("format" = "uri"))]
    pub repository: Option<String>,
    /// The full commit hash: 40 hexadecimal digits.
    #[schemars(required)]
    pub commit: Option<String>,
    /// Pasted pairs are refused with code `not_supported`; these fields are read only to say so.
    #[schemars(skip)]
    pub challenge: Option<String>,
    #[schemars(skip)]
    pub solution: Option<String>,
}

/// Submit through the API or MCP, with the submission limit.
pub async fn create_submission(
    st: &AppState,
    ip: &str,
    b: SubmissionBody,
    via: Via,
) -> Result<(r::SubmissionCreated, Decision), ApiError> {
    // The worker checks a pair from a spec that names the target theorem and its modules; two
    // pasted files do not say which theorem is the target. Refused before it counts as a
    // submission.
    if b.kind.as_deref() == Some("pair") {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "not_supported",
            "QED does not run a challenge and a solution sent as text.",
            "QED does not compare a solution with a challenge you send. A submitted repository is checked as a project: each theorem against its own statement. To list a proof, put the theorem and its proof in a public repository and submit it with its commit.",
        )
        .mcp("QED does not compare a solution with a challenge you send. submit_repository checks a repository as a project: each theorem against its own statement. To list a proof, put the theorem and its proof in a public repository and call submit_repository with its URL and commit."));
    }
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
        other => {
            return Err(ApiError::bad_request(
                format!(
                    "kind must be repository, not {}.",
                    other.unwrap_or("missing")
                ),
                "Send {\"kind\": \"repository\", \"repository\": URL, \"commit\": HASH}.",
            ));
        }
    };
    let c = r.map_err(ApiError::invalid)?;
    Ok((
        r::SubmissionCreated {
            submission_id: c.submission_id,
            candidate_id: c.candidate_id,
            state: c.state,
            already_submitted: c.existing,
            status_url: st.cfg.url(&format!("/submit/{}", c.submission_id)),
            api_url: st
                .cfg
                .url(&format!("/api/v1/submissions/{}", c.submission_id)),
            next: "QED verifies submissions in queue order. Follow this one with GET api_url or the MCP tool get_submission, or open status_url.",
        },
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
    let mut resp = (StatusCode::ACCEPTED, Json(v)).into_response();
    for (k, val) in d.headers() {
        if let Ok(val) = HeaderValue::from_str(&val) {
            resp.headers_mut().insert(k, val);
        }
    }
    Ok(resp)
}

/// Why a theorem a run checked is not listed, in one sentence; `None` when it is listed.
pub fn not_listed_reason(status: &str) -> Option<&'static str> {
    match status {
        "verified" | "conditional" => None,
        "failed" => Some("A kernel rejected it, or a step of the run failed. The run says which."),
        "incomplete" => Some("The proof uses sorry."),
        "unchecked" => Some(
            "Fewer kernels accepted it than QED's listing rule needs. The run shows each kernel's verdict.",
        ),
        _ => Some("QED has not finished a run that judges it."),
    }
}

/// Where a submission stands. Shared with MCP and the submission page.
pub async fn submission_json(st: &AppState, id: &str) -> Result<r::Submission, ApiError> {
    let uuid = Uuid::parse_str(id).map_err(|_| {
        ApiError::bad_request(
            format!("{id} is not a submission id."),
            "Use the submission_id QED returned.",
        )
        .mcp("Pass the submission_id that submit_repository returned.")
    })?;
    let Some(s) = submissions::get(&st.db, uuid).await? else {
        return Err(ApiError::not_found(
            format!("QED has no submission {id}."),
            "Use the submission_id QED returned when you submitted.",
        )
        .mcp("Pass the submission_id that submit_repository returned."));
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
    let running = match s.candidate_id {
        Some(c) => runs::running_for_candidate(&st.db, c).await?,
        None => None,
    };
    let finished = matches!(
        s.state.as_deref(),
        Some("verified" | "failed" | "fault" | "skipped")
    );
    let checked = |(slug, name, status): &(String, String, String)| {
        let project = slug.split_once('/').map(|(p, _)| p).unwrap_or("");
        r::CheckedTheorem {
            theorem: theorem_ref(st, project, name),
            status: status.clone(),
            reason: not_listed_reason(status),
        }
    };
    let (listed, not_listed): (Vec<_>, Vec<_>) = theorems
        .iter()
        .map(checked)
        .partition(|t| t.reason.is_none());
    Ok(r::Submission {
        id: s.id,
        via: s.via.clone(),
        created_at: util::rfc3339(&s.created_at),
        kind: s.kind.clone(),
        state: s.state.clone(),
        reason: s.reason.clone(),
        finished,
        queue_position: position,
        poll_after_seconds: (!finished).then_some(30),
        runs: runs
            .iter()
            .map(|x| r::SubmissionRun {
                verification: verification_ref(st, x.id),
                result: x.result.clone(),
                reason: x.reason.clone(),
                finished_at: util::rfc3339(&x.finished_at),
            })
            .collect(),
        running: running.map(|id| verification_ref(st, id)),
        listed,
        not_listed,
        status_url: st.cfg.url(&format!("/submit/{}", s.id)),
    })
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
) -> Result<(r::CheckAnswer, Decision), ApiError> {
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
        Ok(v) => {
            let mut result = match v {
                Value::Object(o) => o,
                other => serde_json::Map::from_iter([("result".to_string(), other)]),
            };
            result.remove("note");
            Ok((
                r::CheckAnswer {
                    result,
                    note: "PISA checked this file. QED does not list or log the result.",
                },
                d,
            ))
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
    let mut resp = Json(v).into_response();
    for (k, val) in d.headers() {
        if let Ok(val) = HeaderValue::from_str(&val) {
            resp.headers_mut().insert(k, val);
        }
    }
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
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
            let mut resp = Json(r::WitnessPosted {
                id,
                agreement: agreement
                    .as_ref()
                    .and_then(|a| serde_json::to_value(a.verdict).ok())
                    .and_then(|v| v.as_str().map(String::from)),
                compared_with: verification.map(|v| verification_ref(&st, v)),
                detail: serde_json::to_value(&agreement).unwrap_or_default(),
            })
            .into_response();
            *resp.status_mut() = StatusCode::CREATED;
            Ok(resp)
        }
        Err(e @ SubmitError::UnknownWitness(_)) => Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            e.code(),
            e.to_string(),
            format!(
                "Ask QED's operators to register the key: {}. Send the key_id and public_key that `qed-verify witness keygen` printed, a name and an optional URL. Then send this file again.",
                crate::pages::docs::witness_registration(&st.cfg)
            ),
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
    let mut resp = Json(r::Status {
        database: "ok",
        pisa,
        counts: c,
        queue: r::Queue {
            jobs: q
                .jobs
                .iter()
                .map(|(k, s, n)| r::JobCount {
                    kind: k.clone(),
                    state: s.clone(),
                    count: *n,
                })
                .collect(),
            oldest_queued: q.oldest_queued.as_ref().map(util::rfc3339),
            failed_last_day: q.failed_last_day,
        },
        workers: q
            .workers
            .iter()
            .map(|(w, t)| r::Worker {
                name: w.clone(),
                last_locked_at: util::rfc3339(t),
            })
            .collect(),
        candidates: q
            .candidates
            .iter()
            .map(|(s, n)| r::StateCount {
                state: s.clone(),
                count: *n,
            })
            .collect(),
        last_verification_at: q.last_verification.as_ref().map(util::rfc3339),
        verifications_last_day: q.verifications_last_day,
        log_head: head.as_ref().map(|h| head_json(&st, h)),
        fixtures: st.has_fixtures(),
    })
    .into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    Ok(resp)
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

/// The body of `POST /api/v1/statements/find`: a statement, or one of its hashes.
#[derive(Deserialize, Default, JsonSchema)]
pub struct FindBody {
    /// A Lean statement, with or without `theorem name`, such as `theorem t (n : ℕ) : n + 0 = n`.
    #[schemars(length(max = 20000))]
    pub statement: Option<String>,
    /// SHA-256 of the exported type, 64 hexadecimal digits, as theorem records give it.
    #[schemars(regex(pattern = r"^[0-9a-fA-F]{64}$"))]
    pub type_sha256: Option<String>,
    /// SHA-256 of the statement: its type and every definition it uses, as theorem records give it.
    #[schemars(regex(pattern = r"^[0-9a-fA-F]{64}$"))]
    pub statement_sha256: Option<String>,
    /// Similar statements to return: 1 to 50, 10 by default.
    #[schemars(range(min = 1, max = 50))]
    pub limit: Option<i64>,
}

/// "Has this been proved already?" Shared with MCP and the search page.
pub async fn find_statement_json(
    st: &AppState,
    b: &FindBody,
) -> Result<r::StatementMatches, ApiError> {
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
    let limit = match b.limit {
        None => 10,
        Some(n) if (1..=50).contains(&n) => n,
        Some(n) => {
            return Err(ApiError::bad_request(
                format!("limit {n} is out of range."),
                "Use a limit from 1 to 50, or leave it out for 10.",
            ));
        }
    };
    let m = search::find_statement(&st.db, statement, hash, statement_hash, limit).await?;
    Ok(statement_answer(st, &m, statement.is_some()))
}

/// What "has this been proved already?" answers, the same on the site, over REST and over MCP.
pub fn answer_text(m: &search::StatementMatches, text_given: bool) -> String {
    if let Some(p) = &m.problem {
        return format!("This does not read as a Lean statement: {p} QED compared nothing.");
    }
    let found = if !m.by_statement.is_empty() {
        "Yes. QED has verified a theorem with exactly this statement: the same type about the same definitions."
    } else if !m.by_hash.is_empty() {
        "Yes. QED has verified a theorem with exactly this type."
    } else if !m.by_shape.is_empty() {
        "Probably. QED has verified a theorem whose statement is the same once the theorem name, the names of bound variables and spellings such as Nat for ℕ are set aside. QED compared the statements as text, so compare the type hash to be sure."
    } else if !m.disproved.is_empty() {
        return "Probably disproved. QED has verified a theorem that states the negation of this statement, once the theorem name, the names of bound variables and spellings such as Nat for ℕ are set aside: see disproved. QED compared the statements as text, so read the disproof's statement to be sure.".into();
    } else if text_given {
        "No match. QED compared the statement as text, so this does not mean it is unproved."
    } else {
        "No match. QED lists no verified theorem with this hash."
    };
    if m.disproved.is_empty() {
        found.into()
    } else {
        format!(
            "{found} QED has also verified the negation of a statement of the same shape: see disproved."
        )
    }
}

fn statement_answer(
    st: &AppState,
    m: &search::StatementMatches,
    text_given: bool,
) -> r::StatementMatches {
    let exact = m
        .by_statement
        .iter()
        .map(|x| (x, "statement_sha256"))
        .chain(m.by_hash.iter().map(|x| (x, "type_sha256")))
        .chain(m.by_shape.iter().map(|x| (x, "same_statement")))
        .map(|(x, how)| r::MatchedItem {
            item: item(st, x),
            how,
            score: None,
        })
        .collect();
    let similar = m
        .similar
        .iter()
        .map(|(x, score)| r::MatchedItem {
            item: item(st, x),
            how: "similar_statement",
            score: Some((score * 100.0).round() / 100.0),
        })
        .collect();
    let disproved = m
        .disproved
        .iter()
        .map(|x| r::MatchedItem {
            item: item(st, x),
            how: "negation",
            score: None,
        })
        .collect();
    r::StatementMatches {
        answer: answer_text(m, text_given),
        parsed: m.problem.is_none(),
        exact,
        similar,
        disproved,
        note: "QED matches by the statement's SHA-256 (the type and every definition it uses), then by the exported type's SHA-256, then by the statement's text once the theorem name, the names of bound variables and notation such as Nat for ℕ are set aside, then by text similarity with a score from 0 to 1. disproved lists theorems that state the negation of this statement, found the same way: their polarity is disproof for a pair, and their statement starts with ¬. QED does not elaborate the statement. Only theorems QED verified are searched.",
    }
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
