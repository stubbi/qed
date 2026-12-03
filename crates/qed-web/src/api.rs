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
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::net::{Peer, client_ip};
use crate::pages::run::head_valid;
use crate::pisa::CheckRequest;
use crate::ratelimit::{self, Decision};
use crate::responses as r;
use crate::select::{FieldNames, Pick, Selectable, Shape};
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
    /// A batch of `n` that does not fit in what is left of the window, which `d` gives.
    pub fn limited_batch(d: &Decision, n: usize, unit: &str, what: &str) -> ApiError {
        if d.remaining == 0 {
            return ApiError::limited(d, what);
        }
        let mut e = ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            format!(
                "This batch counts as {n} {unit}, and this address has {} of its {} {what} left for this window.",
                d.remaining, d.limit
            ),
            format!(
                "Send at most {} now, or wait {} seconds and send the batch again.",
                d.remaining,
                d.reset.max(1)
            ),
        );
        e.hints.get_or_insert_default().headers = d.headers();
        e
    }
    /// The error as a batch item, an MCP answer or a REST body carries it. Over MCP `next` names
    /// the tool to call.
    pub fn detail(&self, via: Via) -> r::ErrorDetail {
        r::ErrorDetail {
            code: self.code.to_string(),
            message: self.message.clone(),
            next: match via {
                Via::Mcp => self.next_mcp().unwrap_or(&self.next).to_string(),
                _ => self.next.clone(),
            },
            fields: (!self.fields.is_empty()).then(|| {
                self.fields
                    .iter()
                    .map(|f| r::FieldError {
                        field: f.field.to_string(),
                        code: f.code.to_string(),
                        message: f.message.clone(),
                        next: f.next.clone(),
                    })
                    .collect()
            }),
            did_you_mean: (!self.did_you_mean().is_empty()).then(|| self.did_you_mean().to_vec()),
        }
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
        // A value Postgres cannot store as text (a NUL character) is the request's fault, and
        // sending it again cannot help. The inputs are checked before any query; this is the
        // net under those checks.
        if let sqlx::Error::Database(db) = &e
            && matches!(db.code().as_deref(), Some("22021" | "22P05"))
        {
            tracing::warn!(error = %e, "a request held text Postgres refused");
            return ApiError::bad_request(
                "A value in the request holds a character QED cannot read, such as NUL.",
                "Send names, statements and queries without control characters.",
            );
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

/// An answer as JSON, for trimming to the picked fields.
pub fn json_of(v: impl Serialize) -> Result<Value, ApiError> {
    serde_json::to_value(v).map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            format!("QED could not write its answer: {e}."),
            "Send the request again. If it fails again, GET /api/v1/status says whether QED is up.",
        )
    })
}

/// A read's answer with the fields the caller picked. With every field the type is sent as it
/// is, in its own field order; otherwise `trim` keeps the picked fields of its JSON.
fn picked(v: impl Serialize, pick: &Pick, trim: impl FnOnce(&Pick, &mut Value)) -> ApiResult {
    if *pick == Pick::Full {
        return ok(v);
    }
    let mut j = json_of(v)?;
    trim(pick, &mut j);
    ok(j)
}

/// Keep the picked fields of a record of type `T`.
pub fn trim_record<T: Selectable>(pick: &Pick, v: &mut Value) {
    pick.apply(T::shape(), v);
}

/// Keep the picked fields of each record of type `T` in the list at `key`.
pub fn trim_items<T: Selectable>(key: &'static str) -> impl Fn(&Pick, &mut Value) {
    move |pick, v| pick.apply_in(T::shape(), v, key)
}

/// Keep the picked fields of each theorem of a page.
pub fn trim_list(pick: &Pick, v: &mut Value) {
    pick.apply_in(TheoremItem::shape(), v, "items");
    pick.apply_in(r::MatchedItem::shape(), v, "similar_in_meaning");
}

/// Keep the picked fields of a statement's matches: `detail: concise` leaves out the note, and
/// both keep the picked fields of each theorem.
pub fn trim_matches(pick: &Pick, v: &mut Value) {
    pick.apply(r::StatementMatches::shape(), v);
    for key in ["exact", "similar", "disproved"] {
        pick.apply_in(r::MatchedItem::shape(), v, key);
    }
}

/// Keep the picked fields of each answer of a statement batch.
pub fn trim_statement_batch(pick: &Pick, v: &mut Value) {
    if let Some(Value::Array(items)) = v.get_mut("items") {
        for item in items.iter_mut().filter(|i| i.get("error").is_none()) {
            trim_matches(pick, item);
        }
    }
}

/// What a read asks of its records: `?fields=name,status`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FieldsQuery {
    pub fields: Option<String>,
}

/// The fields `fields=` picks of a record shaped as `shape`.
fn fields_of(q: &FieldsQuery, shape: &Shape) -> Result<Pick, ApiError> {
    Pick::fields(q.fields.as_deref(), shape)
}

/// The `POST` endpoints that read. Each counts one read before its body is read, as a `GET`
/// does, so that no body, however long or wrong, is read for free. A batch counts its other items
/// once it knows how many it has.
pub const READ_POSTS: &[&str] = &[
    "/statements/find",
    "/statements/find/batch",
    "/theorems/batch",
];

/// Count reads against the read limit and add the rate-limit headers to every API response. A
/// batch sets its own headers, counted after this one, and they are kept.
pub async fn read_limits(
    State(st): State<Shared>,
    Peer(peer): Peer,
    req: Request,
    next: Next,
) -> Response {
    let ip = client_ip(req.headers(), peer, st.cfg.trust_proxy);
    let path = req.uri().path();
    let path = path.strip_prefix("/api/v1").unwrap_or(path);
    let reads = req.method() == Method::GET
        || req.method() == Method::HEAD
        || (req.method() == Method::POST && READ_POSTS.contains(&path));
    if reads {
        let d = st.limiter.hit(ratelimit::READ, &ip);
        if !d.allowed {
            return ApiError::limited(&d, "reads a minute").into_response();
        }
        let mut resp = next.run(req).await;
        for (k, v) in d.headers() {
            if !resp.headers().contains_key(k)
                && let Ok(v) = HeaderValue::from_str(&v)
            {
                resp.headers_mut().insert(k, v);
            }
        }
        return resp;
    }
    next.run(req).await
}

/// The longest project slug QED looks up, in characters.
pub const MAX_SLUG: usize = 200;
/// The longest theorem name QED looks up, in characters: far longer than any Lean name QED holds.
pub const MAX_NAME: usize = 1_000;
/// The longest search query QED reads, in characters, as the OpenAPI and MCP schemas say.
pub const MAX_QUERY: usize = 300;
/// The largest request body QED reads: axum's default limit for JSON bodies.
pub const MAX_BODY_MB: usize = 2;

/// What to do next after a refused input, over REST and over MCP.
pub struct NextStep<'a> {
    pub rest: &'a str,
    pub mcp: &'a str,
}

/// Refuse text that Postgres cannot take (a NUL character) or that is longer than `max`
/// characters, counted as JSON Schema's `maxLength` counts them, before any query or search runs
/// on it. `what` names the input in the message.
pub fn text_in(what: &str, value: &str, max: usize, next: NextStep) -> Result<(), ApiError> {
    if value.contains('\0') {
        let say = "No Lean name, slug or statement holds one.";
        return Err(ApiError::bad_request(
            format!("{what} holds a NUL character."),
            format!("{say} {}", next.rest),
        )
        .mcp(format!("{say} {}", next.mcp)));
    }
    // A character is at most 4 bytes: a value this short needs no count.
    if value.len() > max {
        let n = value.chars().count();
        if n > max {
            return Err(ApiError::bad_request(
                format!("{what} is {n} characters long; QED reads at most {max}."),
                next.rest,
            )
            .mcp(next.mcp));
        }
    }
    Ok(())
}

/// The error for a JSON body QED cannot read. `example` shows the body it expects.
pub fn body_error(e: axum::extract::rejection::JsonRejection, example: &str) -> ApiError {
    if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return ApiError::bad_request(
            format!("The body is larger than {MAX_BODY_MB} MB, the most QED reads."),
            format!(
                "Send at most {MAX_BODY_MB} MB in one request: split a batch into smaller ones."
            ),
        );
    }
    // serde names an unknown key in its message, and may name it twice; cut each long word, as
    // every echo of the input is cut, and keep what serde says about it.
    let text: Vec<String> = e
        .body_text()
        .split_whitespace()
        .map(|w| util::clip(w, 60))
        .collect();
    ApiError::bad_request(
        format!(
            "The body is not the JSON QED expects: {}",
            util::clip(&text.join(" "), 400)
        ),
        example,
    )
}

/// The API's answer to a method a route does not take, such as `GET` on a batch: a JSON error
/// that names the methods it takes.
pub async fn method_not_allowed(
    method: Method,
    axum::extract::OriginalUri(uri): axum::extract::OriginalUri,
) -> ApiError {
    let path = uri.path();
    let takes = crate::openapi::methods_for(path);
    let template = takes
        .first()
        .map(|(_, t)| t.to_string())
        .unwrap_or_else(|| path.to_string());
    let methods: Vec<String> = takes.iter().map(|(m, _)| m.to_uppercase()).collect();
    ApiError::new(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        format!("{template} does not take {method}."),
        format!(
            "Send {} {template}. GET /api/openapi.json describes every endpoint.",
            methods.join(" or ")
        ),
    )
}

/// The query parameters each endpoint takes. Any other parameter is refused, so that a typo such
/// as `since=` does not silently return everything.
const PARAMS: &[(&str, &[&str])] = &[
    ("/theorems", LIST_PARAMS),
    ("/theorems/{project}/{*name}", &["fields"]),
    (
        "/statements/find",
        &[
            "statement",
            "type_sha256",
            "statement_sha256",
            "limit",
            "fields",
        ],
    ),
    ("/verifications/{id}", &["fields"]),
    ("/log/entries", &["after", "limit", "fields"]),
    ("/log/entries/{seq}", &["fields"]),
    ("/sources", &["fields"]),
    ("/sources/{id}", &["fields"]),
    ("/projects", &["fields"]),
    ("/projects/{slug}", &["fields"]),
    (
        "/projects/{slug}/builds/{commit}",
        &["toolchain", "limit", "cursor", "runs_cursor", "fields"],
    ),
    ("/fields", &["fields"]),
    ("/submissions/{id}", &["fields"]),
];

/// Refuse query parameters an endpoint does not take, naming the ones it does. A `POST` reads its
/// input from its body only, so it takes none: `POST /statements/find?fields=name` would otherwise
/// pass a parameter the handler never reads. A method the route does not take passes untouched,
/// so that its 405, which names the method to use, comes first.
pub async fn known_params(path: MatchedPath, req: Request, next: Next) -> Response {
    let route = path.as_str().trim_start_matches("/api/v1");
    if !takes_method(path.as_str(), req.method()) {
        return next.run(req).await;
    }
    let allowed: &[&str] = if req.method() == Method::POST {
        &[]
    } else {
        PARAMS
            .iter()
            .find(|(p, _)| *p == route)
            .map(|(_, a)| *a)
            .unwrap_or(&[])
    };
    if let Some(query) = req.uri().query() {
        for (k, _) in url::form_urlencoded::parse(query.as_bytes()) {
            if !allowed.contains(&k.as_ref()) {
                let next_step = match body_keys(route) {
                    Some(keys) if req.method() == Method::POST => {
                        body_next(path.as_str(), &k, &keys)
                    }
                    _ if allowed.is_empty() => {
                        format!("{} takes no query parameters.", path.as_str())
                    }
                    _ => format!("{} takes: {}.", path.as_str(), allowed.join(", ")),
                };
                let near: Vec<Value> = allowed
                    .iter()
                    .filter(|a| a.contains(k.as_ref()) || k.contains(*a))
                    .map(|a| Value::String(a.to_string()))
                    .collect();
                return ApiError::bad_request(
                    format!("Unknown parameter {}.", util::clip(&k, 60)),
                    next_step,
                )
                .suggest(near)
                .into_response();
            }
        }
    }
    next.run(req).await
}

/// Whether the route `template` (as the router names it) answers `method` other than with a 405,
/// by the operations the OpenAPI document lists. `HEAD` is answered as `GET`.
fn takes_method(template: &str, method: &Method) -> bool {
    let template = template.replace("{*name}", "{name}");
    let method = if *method == Method::HEAD {
        "get".to_string()
    } else {
        method.as_str().to_ascii_lowercase()
    };
    crate::openapi::PATHS
        .iter()
        .any(|(m, p)| *m == method && *p == template)
}

/// The keys of the JSON body a `POST` route reads, from the type it reads the body into.
fn body_keys(route: &str) -> Option<Vec<String>> {
    use schemars::generate::Contract;
    let schema = match route {
        "/statements/find" => crate::openapi::marked::<FindBody>(Contract::Deserialize),
        "/statements/find/batch" => {
            crate::openapi::marked::<StatementBatchBody>(Contract::Deserialize)
        }
        "/theorems/batch" => crate::openapi::marked::<TheoremBatchBody>(Contract::Deserialize),
        "/submissions" => crate::openapi::marked::<SubmissionBody>(Contract::Deserialize),
        "/check" => crate::openapi::marked::<CheckRequest>(Contract::Deserialize),
        _ => return None,
    };
    Some(
        schema
            .get("properties")
            .and_then(|p| p.as_object())
            .map(|p| p.keys().cloned().collect())
            .unwrap_or_default(),
    )
}

/// What to do when a `POST` that reads a JSON body gets the query parameter `sent`: put it in the
/// body, when the body has such a key.
fn body_next(path: &str, sent: &str, keys: &[String]) -> String {
    let reads = format!(
        "POST {path} reads only its JSON body, which takes {}.",
        crate::select::words(keys)
    );
    match sent {
        "fields" if keys.iter().any(|k| k == "fields") => format!(
            "Put fields in the JSON body, as a comma-separated string or an array of names. {reads}"
        ),
        k if keys.iter().any(|x| x == k) => format!("Put {k} in the JSON body. {reads}"),
        _ => reads,
    }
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
                let next = if text.contains("duplicate field") {
                    "Send each parameter once. fields takes one comma-separated list, such as fields=name,statement."
                } else {
                    "Check the types: limit is a number, dates are 2026-12-01 or RFC 3339."
                };
                Err(ApiError::bad_request(
                    format!("The query string does not parse: {text}."),
                    next,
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
            "Pass back next_cursor from the previous page exactly, with the same query, filters, project or commit, or leave cursor out to start again.",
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
    /// Which fields of each theorem to send, over REST.
    pub fields: Option<String>,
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
    "fields",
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
    text_in(
        "The project",
        slug,
        MAX_SLUG,
        NextStep {
            rest: "GET /api/v1/projects lists every project's slug.",
            mcp: "Call list_projects for every project's slug.",
        },
    )?;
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

/// Ranked matches for `q`, or with no `q` the newest verified theorems (by first verification,
/// or by last run with `sort=last_verified`), filtered. Both page by keyset cursor.
pub async fn theorem_page(
    st: &AppState,
    req: &ListRequest,
    default_limit: i64,
) -> Result<TheoremPage, ApiError> {
    let limit = limit_of(req.limit, default_limit)?;
    let q = some(&req.q).unwrap_or("").to_string();
    text_in(
        "The query",
        &q,
        MAX_QUERY,
        NextStep {
            rest: "Search with fewer words, or ask POST /api/v1/statements/find about a whole statement.",
            mcp: "Search with fewer words, or call find_statement with a whole statement.",
        },
    )?;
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
pub fn page_json(st: &AppState, page: &TheoremPage) -> r::TheoremList {
    r::TheoremList {
        items: page.rows.iter().map(|x| item(st, x)).collect(),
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

/// A theorem as every list, search and lookup over REST and MCP returns it. The marks on its
/// fields say which `fields=` always keeps and which `detail: concise` sends (`crate::select`).
#[derive(Serialize, JsonSchema)]
#[schemars(extend("x-record" = "theorem"))]
pub struct TheoremItem {
    #[schemars(extend("x-detail" = "concise"))]
    pub project: String,
    #[schemars(extend("x-detail" = "concise"))]
    pub name: String,
    /// `{project}/{name}`: the stable id of the theorem.
    pub slug: String,
    /// The theorem's page.
    #[schemars(extend("x-detail" = "concise"))]
    pub url: String,
    pub api_url: String,
    #[schemars(extend("enum" = ["verified", "conditional", "failed", "pending", "incomplete", "unchecked"], "x-detail" = "always"))]
    pub status: String,
    /// When the run behind `status` finished: the date to report with the status.
    #[schemars(extend("x-detail" = "always"))]
    pub checked_at: Option<String>,
    /// The declaration as Lean checked it: `theorem Name binders : type`. For a disproof, the
    /// solution's theorem, which states the negation of `name`'s statement.
    #[schemars(extend("x-detail" = "concise"))]
    pub statement: String,
    /// `disproof`: QED verified that the statement `name` refers to does not hold, and
    /// `statement` is its negation. Report it as "a disproof of {name}", never as {name} verified.
    /// `proof` (a pair) or null (a project's theorem): the record proves `statement`.
    #[schemars(extend("enum" = ["proof", "disproof", null], "x-detail" = "always"))]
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
    #[schemars(extend("x-detail" = "concise"))]
    pub nonstandard_axioms: Vec<String>,
    /// The run behind the status.
    pub verification: Option<VerificationRef>,
    /// One sentence to report: what QED verified and when. For a disproof it says "a disproof of
    /// {name}", never that {name} was verified; for a conditional theorem it names the axioms.
    pub summary: String,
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
        checked_at: r.checked_at.as_ref().map(util::rfc3339),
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
    }
}

/// `GET /api/v1/theorems`
pub async fn list_theorems(
    State(st): State<Shared>,
    ApiQuery(q): ApiQuery<ListRequest>,
) -> ApiResult {
    let pick = Pick::fields(q.fields.as_deref(), TheoremItem::shape())?;
    let page = theorem_page(&st, &q, 20).await?;
    let mut out = page_json(&st, &page);
    let text = q.q.clone().unwrap_or_default();
    if q.cursor.is_none() && text.trim().len() >= 3 && st.pisa.configured() {
        out.similar_in_meaning = Some(similar_in_meaning(&st, &text, &q, &page.rows).await?);
    }
    picked(out, &pick, trim_list)
}

/// Theorems PISA's search by meaning finds for `q` that the ranked page does not already hold,
/// with the same project, field and status filters. Empty when PISA does not answer.
pub async fn similar_in_meaning(
    st: &AppState,
    q: &str,
    req: &ListRequest,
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
        .map(|x| r::MatchedItem {
            item: item(st, x),
            how: "similar_in_meaning",
            score: None,
        })
        .collect())
}

/// The JSON of a theorem with the fields `pick` keeps, shared with MCP.
pub async fn theorem_json(
    st: &AppState,
    project: &str,
    name: &str,
    pick: &Pick,
) -> Result<r::TheoremRecord, ApiError> {
    theorem_name_in(name)?;
    let p = resolve_project(st, project).await?;
    let Some(t) = theorems::detail(&st.db, &format!("{}/{name}", p.slug)).await? else {
        return Err(no_theorem(st, &p.slug, name).await?);
    };
    theorem_record(st, t, pick).await
}

/// Refuse a theorem name QED cannot look up, before the lookup and the search for near names.
fn theorem_name_in(name: &str) -> Result<(), ApiError> {
    let say = "Give the full Lean name, such as Nat.Prime.two_le.";
    text_in(
        "The name",
        name,
        MAX_NAME,
        NextStep {
            rest: say,
            mcp: say,
        },
    )
}

/// What QED searches for near a name it does not have: the whole name, or its last parts when it
/// is longer than a search query may be.
fn search_text(name: &str) -> String {
    if name.chars().count() <= MAX_QUERY {
        return name.to_string();
    }
    let mut out: Vec<&str> = Vec::new();
    let mut len = 0;
    for part in name.rsplit('.') {
        let n = part.chars().count() + usize::from(!out.is_empty());
        if len + n > MAX_QUERY {
            break;
        }
        len += n;
        out.push(part);
    }
    if out.is_empty() {
        let skip = name.chars().count() - MAX_QUERY;
        return name.chars().skip(skip).collect();
    }
    out.reverse();
    out.join(".")
}

/// The error for a theorem a project does not have, with up to three near names.
async fn no_theorem(st: &AppState, project: &str, name: &str) -> Result<ApiError, ApiError> {
    let query = search_text(name);
    let near = nearby(st, Some(project), &query).await?;
    let hint = match near.first() {
        Some(n) => format!("Did you mean {}? ", n["name"].as_str().unwrap_or("")),
        None => String::new(),
    };
    Ok(ApiError::not_found(
        format!("QED has no theorem {} in {project}.", util::clip(name, 200)),
        format!(
            "{hint}Search with GET /api/v1/theorems?q={}. QED keeps a record of every theorem it has run, listed or not.",
            util::q(&query)
        ),
    )
    .mcp(format!("{hint}Call search_theorems with query \"{query}\"."))
    .suggest(near))
}

/// A theorem's record. The fields that take a query of their own (its dependencies, the theorems
/// that use it, its runs, its DOI and model reviews) are read only when `pick` keeps them; the
/// others stay empty and are trimmed before they are sent.
pub async fn theorem_record(
    st: &AppState,
    t: theorems::TheoremDetail,
    pick: &Pick,
) -> Result<r::TheoremRecord, ApiError> {
    let wants = |field: &str| pick.keeps(r::TheoremRecord::shape(), field);
    let listed = read::LISTED.contains(&t.status.as_str());
    let ks = kernels::from_json(t.kernels.as_ref().unwrap_or(&Value::Null));
    let tally = kernels::tally(&ks);
    let disproof = read::is_disproof(t.polarity.as_deref());
    let uses = t.uses.clone().unwrap_or_default();
    let deps = if wants("uses_listed") {
        theorems::by_names(&st.db, &uses, t.project_id).await?
    } else {
        vec![]
    };
    let (dependents, dep_total) = if wants("used_by") {
        theorems::dependents(&st.db, &t.name, 50).await?
    } else {
        (vec![], 0)
    };
    let runs = if wants("runs") {
        theorems::runs(
            &st.db,
            t.project_id,
            &t.name,
            t.verification_id,
            t.kind.as_deref() == Some("pair") || t.polarity.is_some(),
        )
        .await?
    } else {
        vec![]
    };
    let axioms = t.axioms.clone().unwrap_or_default();
    let kind = t.kind.clone().unwrap_or_else(|| "theorem".into());
    let at = theorem_ref(st, &t.project_slug, &t.name);
    let (doi, reviews) = match &t.statement_sha256 {
        Some(h) if listed => (
            if wants("doi") || wants("doi_url") {
                read::trust::theorem_doi(&st.db, t.id, h).await?
            } else {
                None
            },
            if wants("model_reviews") {
                read::trust::model_reviews(&st.db, t.id, h).await?
            } else {
                vec![]
            },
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
        checked_at: t.finished_at.as_ref().map(util::rfc3339),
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
    ApiQuery(q): ApiQuery<FieldsQuery>,
) -> ApiResult {
    let pick = fields_of(&q, r::TheoremRecord::shape())?;
    let t = theorem_json(&st, &project, &name, &pick).await?;
    picked(t, &pick, trim_record::<r::TheoremRecord>)
}

/// The most references a theorem batch takes.
pub const BATCH_THEOREMS: usize = 100;
/// The most statements a statement batch takes.
pub const BATCH_STATEMENTS: usize = 50;

/// A theorem a batch names.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TheoremName {
    /// Project slug, such as mathlib, in any letter case.
    pub project: String,
    /// Full Lean name, such as Nat.Prime.two_le.
    pub name: String,
}

/// The body of `POST /api/v1/theorems/batch`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TheoremBatchBody {
    /// 1 to 100 theorems, each by project and name.
    #[schemars(length(min = 1, max = 100))]
    pub theorems: Vec<TheoremName>,
    /// The fields of each record, as the `fields` parameter of
    /// GET /api/v1/theorems/{project}/{name} names them. Every field when left out.
    pub fields: Option<FieldNames<r::TheoremRecord>>,
}

/// Refuse a batch with no items or more than `max`, before it counts against a limit.
fn batch_size(n: usize, max: usize, what: &str, example: &str) -> Result<(), ApiError> {
    if n == 0 {
        return Err(ApiError::bad_request(
            format!("{what} is empty."),
            format!("Send 1 to {max} items in {what}, each like {example}."),
        ));
    }
    if n > max {
        return Err(ApiError::bad_request(
            format!("{what} has {n} items; a batch takes at most {max}."),
            format!("Split them into batches of at most {max}."),
        ));
    }
    Ok(())
}

/// Count a batch of `n` against the caller's limit: one read each over REST, one request each over
/// MCP. The HTTP request that carries the batch has counted one already (`read_limits`,
/// `mcp_dispatch`), so the batch counts the other `n - 1`.
fn charge(st: &AppState, ip: &str, n: usize, via: Via) -> Result<Decision, ApiError> {
    let (limit, unit, what) = match via {
        Via::Mcp => (ratelimit::MCP, "requests", "MCP requests a minute"),
        _ => (ratelimit::READ, "reads", "reads a minute"),
    };
    let extra = u32::try_from(n.saturating_sub(1)).unwrap_or(u32::MAX);
    let d = st.limiter.hit_n(limit, ip, extra);
    if !d.allowed {
        return Err(ApiError::limited_batch(&d, n, unit, what));
    }
    Ok(d)
}

/// The records of up to 100 theorems, one answer per reference and in the same order: the record
/// with the fields `pick` keeps, or an error with a code, a message and a next step. One query
/// reads every record; a record's own queries run only for the fields `pick` keeps, so a batch of
/// N costs at most what N calls of `get_theorem` cost. Shared with MCP.
pub async fn theorem_batch(
    st: &AppState,
    refs: &[TheoremName],
    pick: &Pick,
    via: Via,
    ip: &str,
) -> Result<(r::TheoremBatch, Decision), ApiError> {
    batch_size(
        refs.len(),
        BATCH_THEOREMS,
        "theorems",
        "{\"project\": \"mathlib\", \"name\": \"Nat.Prime.two_le\"}",
    )?;
    let d = charge(st, ip, refs.len(), via)?;
    let refuse = |e: ApiError| {
        r::TheoremAnswer::Refused(r::ItemError {
            error: e.detail(via),
        })
    };
    // Each project is looked up once, however many references name it.
    let mut projects: std::collections::HashMap<&str, Result<String, r::ItemError>> =
        std::collections::HashMap::new();
    for t in refs {
        if projects.contains_key(t.project.as_str()) || t.project.trim().is_empty() {
            continue;
        }
        let found = match resolve_project(st, &t.project).await {
            Ok(p) => Ok(p.slug),
            Err(e) if e.code == "not_found" || e.code == "bad_request" => Err(r::ItemError {
                error: e.detail(via),
            }),
            Err(e) => return Err(e),
        };
        projects.insert(&t.project, found);
    }
    let slug = |t: &TheoremName| -> Option<String> {
        match projects.get(t.project.as_str()) {
            Some(Ok(p)) if !t.name.trim().is_empty() && theorem_name_in(&t.name).is_ok() => {
                Some(format!("{p}/{}", t.name))
            }
            _ => None,
        }
    };
    let slugs: Vec<String> = refs.iter().filter_map(slug).collect();
    let found: std::collections::HashMap<String, theorems::TheoremDetail> =
        theorems::details(&st.db, &slugs)
            .await?
            .into_iter()
            .map(|t| (t.slug.clone(), t))
            .collect();
    let mut items = Vec::with_capacity(refs.len());
    for t in refs {
        // An empty project is never looked up, so it has no entry in `projects`.
        let answer = match projects.get(t.project.as_str()) {
            Some(Err(e)) => r::TheoremAnswer::Refused(e.clone()),
            Some(Ok(p)) if !t.name.trim().is_empty() => match theorem_name_in(&t.name) {
                Err(e) => refuse(e),
                Ok(()) => match slug(t).and_then(|s| found.get(&s)) {
                    Some(detail) => r::TheoremAnswer::Found(Box::new(
                        theorem_record(st, detail.clone(), pick).await?,
                    )),
                    None => refuse(by_name(no_theorem(st, p, &t.name).await?)),
                },
            },
            _ => refuse(ApiError::bad_request(
                "A reference needs a project and a name.",
                "Name each theorem as {\"project\": \"mathlib\", \"name\": \"Nat.Prime.two_le\"}.",
            )),
        };
        items.push(answer);
    }
    Ok((r::TheoremBatch { items }, d))
}

/// The error with each theorem it suggests named by project and name only: a batch of misses would
/// otherwise carry three full references for each.
fn by_name(mut e: ApiError) -> ApiError {
    if let Some(h) = e.hints.as_mut() {
        for v in h.did_you_mean.iter_mut() {
            if let Value::Object(o) = v {
                o.retain(|k, _| k == "project" || k == "name");
            }
        }
    }
    e
}

/// Keep the picked fields of each record of a theorem batch.
pub fn trim_theorem_batch(pick: &Pick, v: &mut Value) {
    pick.apply_in(r::TheoremRecord::shape(), v, "items");
}

/// The rate-limit headers of a decision, on a response no cache keeps.
fn uncached(v: impl Serialize, d: &Decision) -> ApiResult {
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

/// `POST /api/v1/theorems/batch`
pub async fn post_theorem_batch(
    State(st): State<Shared>,
    Peer(peer): Peer,
    headers: HeaderMap,
    body: Result<Json<TheoremBatchBody>, axum::extract::rejection::JsonRejection>,
) -> ApiResult {
    let Json(b) = body.map_err(|e| {
        body_error(
            e,
            "Send {\"theorems\": [{\"project\": \"mathlib\", \"name\": \"Nat.Prime.two_le\"}]} with Content-Type: application/json, and fields if you want fewer fields.",
        )
    })?;
    let pick = Pick::from_body(&b.fields, r::TheoremRecord::shape())?;
    let ip = client_ip(&headers, peer, st.cfg.trust_proxy);
    let (batch, d) = theorem_batch(&st, &b.theorems, &pick, Via::Api, &ip).await?;
    if pick == Pick::Full {
        return uncached(batch, &d);
    }
    let mut v = json_of(batch)?;
    trim_theorem_batch(&pick, &mut v);
    uncached(v, &d)
}

/// The JSON of a verification, or of a run QED has not sealed yet, shared with MCP. Its steps,
/// signed head and witnesses are read only when `pick` keeps them.
pub async fn verification_json(
    st: &AppState,
    id: &str,
    pick: &Pick,
) -> Result<r::VerificationRecord, ApiError> {
    let wants = |field: &str| pick.keeps(r::VerificationRecord::shape(), field);
    let v = verification_or_run(st, id).await?;
    let sealed = !v.attestation_sha256.is_empty();
    let steps = if wants("steps") {
        runs::steps(&st.db, v.id, &v.attestation).await?
    } else {
        vec![]
    };
    let head = match v.log_seq {
        Some(s) if wants("head") => qlog::head_covering(&st.db, s).await?,
        _ => None,
    };
    let witnesses = if wants("witnesses") {
        runs::witnesses(&st.db, v.id).await?
    } else {
        vec![]
    };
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
        subject: {
            let kind = v.candidate_kind.clone().unwrap_or_else(|| {
                if v.build_id.is_some() {
                    "build".into()
                } else {
                    "pair".into()
                }
            });
            r::Subject {
                project: v.project_slug.clone(),
                commit: v.commit.clone(),
                // A run not sealed yet records its build under its environment's toolchain.
                toolchain: (kind == "build")
                    .then(|| v.build_toolchain.clone().or_else(|| v.toolchain.clone()))
                    .flatten(),
                candidate: v.candidate_external_id.clone(),
                kind,
            }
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
pub async fn get_verification(
    State(st): State<Shared>,
    Path(id): Path<String>,
    ApiQuery(q): ApiQuery<FieldsQuery>,
) -> ApiResult {
    let pick = fields_of(&q, r::VerificationRecord::shape())?;
    let v = verification_json(&st, &id, &pick).await?;
    picked(v, &pick, trim_record::<r::VerificationRecord>)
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
    pub fields: Option<String>,
}

/// `GET /api/v1/log/entries`
pub async fn log_entries(
    State(st): State<Shared>,
    ApiQuery(q): ApiQuery<EntriesQuery>,
) -> ApiResult {
    let pick = Pick::fields(q.fields.as_deref(), r::LogEntry::shape())?;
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
    let page = entries_json(&st, q.after.unwrap_or(0), limit).await?;
    picked(page, &pick, trim_items::<r::LogEntry>("entries"))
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
pub async fn log_entry(
    State(st): State<Shared>,
    Path(seq): Path<i64>,
    ApiQuery(q): ApiQuery<FieldsQuery>,
) -> ApiResult {
    let pick = fields_of(&q, r::LogEntry::shape())?;
    match qlog::entry(&st.db, seq).await? {
        Some(e) => picked(entry_json(&e), &pick, trim_record::<r::LogEntry>),
        None => Err(ApiError::not_found(
            format!("The log has no entry {seq}."),
            "GET /api/v1/log/head gives the newest signed position.",
        )),
    }
}

/// `GET /api/v1/sources`
pub async fn list_sources(
    State(st): State<Shared>,
    ApiQuery(q): ApiQuery<FieldsQuery>,
) -> ApiResult {
    let pick = fields_of(&q, r::Source::shape())?;
    picked(
        sources_json(&st).await?,
        &pick,
        trim_items::<r::Source>("items"),
    )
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
pub async fn get_source(
    State(st): State<Shared>,
    Path(id): Path<String>,
    ApiQuery(q): ApiQuery<FieldsQuery>,
) -> ApiResult {
    let pick = fields_of(&q, r::Source::shape())?;
    text_in(
        "The source id",
        &id,
        MAX_SLUG,
        NextStep {
            rest: "GET /api/v1/sources lists every source's id.",
            mcp: "Call list_sources for every source's id.",
        },
    )?;
    match registry::source(&st.db, &id).await? {
        Some(s) => picked(source_json(&st, &s), &pick, trim_record::<r::Source>),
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
pub async fn list_projects(
    State(st): State<Shared>,
    ApiQuery(q): ApiQuery<FieldsQuery>,
) -> ApiResult {
    let pick = fields_of(&q, r::Project::shape())?;
    picked(
        projects_json(&st).await?,
        &pick,
        trim_items::<r::Project>("items"),
    )
}

/// `GET /api/v1/projects/{slug}`
pub async fn get_project(
    State(st): State<Shared>,
    Path(slug): Path<String>,
    ApiQuery(q): ApiQuery<FieldsQuery>,
) -> ApiResult {
    let pick = fields_of(&q, r::Project::shape())?;
    let p = project_json(&st, &resolve_project(&st, &slug).await?);
    picked(p, &pick, trim_record::<r::Project>)
}

/// The runs a page of a build carries, newest first; `runs.total` counts them all.
pub const BUILD_RUNS: i64 = 20;

/// A commit as a caller may name it: its full hash, or its first 7 or more hexadecimal digits.
fn commit_in(commit: &str, slug: &str) -> Result<String, ApiError> {
    let c = commit.trim();
    if (7..=64).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(c.to_ascii_lowercase());
    }
    Err(ApiError::bad_request(
        format!(
            "{} is not a commit: QED reads 7 to 64 hexadecimal digits.",
            util::clip(commit, 80)
        ),
        format!(
            "Give the full commit hash or its first 7 digits. GET /api/v1/projects/{} names the newest build in latest_commit.",
            util::seg(slug)
        ),
    )
    .mcp("Give the full commit hash or its first 7 digits. get_project names the newest build in latest_commit."))
}

/// What a build request names: the project, the commit, and the toolchain when the caller gave one.
pub struct BuildRequest<'a> {
    pub project: &'a str,
    pub commit: &'a str,
    pub toolchain: Option<&'a str>,
    pub limit: Option<i64>,
    /// `theorems.next_cursor` of the previous page.
    pub cursor: Option<&'a str>,
    /// `runs.next_cursor` of the previous page.
    pub runs_cursor: Option<&'a str>,
}

/// The build a request names, or why QED cannot say which one. A prefix of several commits, or a
/// commit built with several toolchains, is refused with the choices, never answered with one of
/// them.
async fn named_build(
    st: &AppState,
    p: &registry::Project,
    commit: &str,
    toolchain: Option<&str>,
) -> Result<registry::Build, ApiError> {
    let slug = p.slug.as_str();
    let path = format!("/api/v1/projects/{}/builds", util::seg(slug));
    match registry::find_build(&st.db, p.id, commit, toolchain).await? {
        registry::BuildMatch::One(b) => Ok(*b),
        registry::BuildMatch::Commits { builds, more } => {
            let mut commits: Vec<String> = Vec::new();
            for b in builds {
                if !commits.contains(&b.commit) {
                    commits.push(b.commit);
                }
            }
            let n = format!("{}{}", if more { "at least " } else { "" }, commits.len());
            let first = commits.first().cloned().unwrap_or_default();
            Err(ApiError::bad_request(
                format!("{commit} fits {n} commits of {slug}; QED does not choose one."),
                format!("Give more digits of the commit, such as GET {path}/{first}. did_you_mean names the newest."),
            )
            .mcp(format!("Call get_build with more digits of the commit, such as {first}. did_you_mean names the newest."))
            .suggest(commits.into_iter().map(Value::String).collect()))
        }
        registry::BuildMatch::Toolchains(builds) => {
            let full = builds.first().map(|b| b.commit.clone()).unwrap_or_default();
            // Each build with its newest run, which is what tells them apart: a run in an
            // environment whose toolchain is not the commit's faults, so one of them may hold no
            // pass at all.
            let each: Vec<String> = builds
                .iter()
                .map(|b| match (&b.result, &b.checked_at) {
                    (Some(r), Some(at)) => format!(
                        "{} (newest run: {r} on {})",
                        b.toolchain,
                        at.format("%Y-%m-%d")
                    ),
                    _ => format!("{} (no public run)", b.toolchain),
                })
                .collect();
            // The example is a build whose newest run passed, where there is one: the newest
            // build is no better a guess than any other.
            let example = builds
                .iter()
                .find(|b| b.result.as_deref() == Some("pass"))
                .or(builds.first())
                .map(|b| b.toolchain.clone())
                .unwrap_or_default();
            let passed = builds
                .iter()
                .filter(|b| b.result.as_deref() == Some("pass"))
                .count();
            let which = match passed {
                0 => "For example,",
                1 => "The build whose newest run passed is",
                _ => "One whose newest run passed is",
            };
            Err(ApiError::bad_request(
                format!(
                    "QED built {slug} at {full} with {} toolchains: {}. QED does not choose one.",
                    builds.len(),
                    crate::select::words(&each)
                ),
                format!(
                    "Name one with toolchain. {which} GET {path}/{full}?toolchain={}.",
                    util::q(&example)
                ),
            )
            .mcp(format!(
                "Call get_build with toolchain. {which} toolchain \"{example}\"."
            ))
            .suggest(
                builds
                    .into_iter()
                    .map(|b| Value::String(b.toolchain))
                    .collect(),
            ))
        }
        registry::BuildMatch::None => {
            // A toolchain the commit was not built with names the ones it was.
            let other = match toolchain {
                Some(_) => registry::find_build(&st.db, p.id, commit, None).await?,
                None => registry::BuildMatch::None,
            };
            if let Some(t) = toolchain
                && !matches!(other, registry::BuildMatch::None)
            {
                let made: Vec<String> = match other {
                    registry::BuildMatch::One(b) => vec![b.toolchain],
                    registry::BuildMatch::Toolchains(bs) => {
                        bs.into_iter().map(|b| b.toolchain).collect()
                    }
                    _ => vec![],
                };
                let say = if made.is_empty() {
                    "Leave toolchain out to see which builds the commit names.".to_string()
                } else {
                    format!("Leave toolchain out, or give {}.", words_or(&made))
                };
                return Err(ApiError::not_found(
                    format!(
                        "QED has not built {slug} at {commit} with the toolchain {}.",
                        util::clip(t, 80)
                    ),
                    say.clone(),
                )
                .mcp(say)
                .suggest(made.into_iter().map(Value::String).collect()));
            }
            let mut newest: Vec<String> = Vec::new();
            for b in registry::builds(&st.db, p.id, 10).await? {
                if !newest.contains(&b.commit) && newest.len() < 3 {
                    newest.push(b.commit);
                }
            }
            let (rest, mcp) = match newest.first() {
                Some(c) => (
                    format!("QED built {slug} most recently at {c}: GET {path}/{c}."),
                    format!(
                        "QED built {slug} most recently at {c}: call get_build with that commit."
                    ),
                ),
                None => (
                    format!("QED has no build of {slug} yet."),
                    format!("QED has no build of {slug} yet."),
                ),
            };
            Err(ApiError::not_found(
                format!("QED has not built {slug} at {commit}."),
                format!("{rest} POST /api/v1/submissions queues a commit QED has not built."),
            )
            .mcp(format!(
                "{mcp} submit_repository queues a commit QED has not built."
            ))
            .suggest(newest.into_iter().map(Value::String).collect()))
        }
    }
}

/// `a`, `a or b`, `a, b or c`.
fn words_or(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

/// The run after which a page of runs starts: a `runs.next_cursor`.
fn runs_after(
    cursor: Option<&str>,
) -> Result<Option<(chrono::DateTime<chrono::Utc>, Uuid)>, ApiError> {
    match cursor_decode(cursor, 'u')? {
        None => Ok(None),
        Some(k) => theorems::RecentKey::decode(&k)
            .map(|k| Some((k.at, k.id)))
            .ok_or_else(bad_cursor),
    }
}

/// A project at one commit with one page of its runs and one page of its listed theorems, by
/// name. Shared with MCP. A private project, build or run answers as one QED does not have.
pub async fn build_json(st: &AppState, req: &BuildRequest<'_>) -> Result<r::Build, ApiError> {
    let limit = limit_of(req.limit, 20)?;
    // A cursor is a name QED gave out, of any length: Lean bounds names by their parts, not their
    // characters, and Postgres compresses a long name before it indexes it. The URI and the MCP
    // body limits bound what a request can send.
    let after = match cursor_decode(req.cursor, 'b')? {
        Some(name) if name.contains('\0') => return Err(bad_cursor()),
        other => other,
    };
    let runs_after = runs_after(req.runs_cursor)?;
    let toolchain = req.toolchain.map(str::trim).filter(|t| !t.is_empty());
    if let Some(t) = toolchain {
        text_in(
            "The toolchain",
            t,
            MAX_SLUG,
            NextStep {
                rest: "Give a toolchain as a build names it, such as leanprover/lean4:v4.36.0 or v4.36.0.",
                mcp: "Give a toolchain as a build names it, such as leanprover/lean4:v4.36.0 or v4.36.0.",
            },
        )?;
    }
    let p = resolve_project(st, req.project).await?;
    let commit = commit_in(req.commit, &p.slug)?;
    let b = named_build(st, &p, &commit, toolchain).await?;
    let runs = registry::build_runs(&st.db, b.id, runs_after, Some(BUILD_RUNS + 1)).await?;
    let more_runs = runs.len() as i64 > BUILD_RUNS;
    let runs: Vec<_> = runs.into_iter().take(BUILD_RUNS as usize).collect();
    // The status of the build is its newest run's, which a later page of runs does not hold.
    let newest = match runs_after {
        None => runs.first().cloned(),
        Some(_) => registry::build_runs(&st.db, b.id, None, Some(1))
            .await?
            .into_iter()
            .next(),
    };
    let runs_total = registry::build_run_count(&st.db, b.id).await?;
    let rows = theorems::by_build(&st.db, b.id, after.as_deref(), limit + 1).await?;
    let more = rows.len() as i64 > limit;
    let rows: Vec<_> = rows.into_iter().take(limit as usize).collect();
    // Counting reads every theorem of the build, which a page does not: the first page counts,
    // and a page reached with a cursor costs only its own rows.
    let total = if after.is_none() {
        Some(theorems::build_count(&st.db, b.id).await?)
    } else {
        None
    };
    // Both addresses name the toolchain, so that they name this build even after the commit is
    // built with another one (util::build_path).
    Ok(r::Build {
        project: p.slug.clone(),
        commit: b.commit.clone(),
        url: st
            .cfg
            .url(&util::build_path(&p.slug, &b.commit, &b.toolchain)),
        api_url: st.cfg.url(&format!(
            "/api/v1/projects/{}/builds/{}?toolchain={}",
            util::seg(&p.slug),
            b.commit,
            util::q(&b.toolchain)
        )),
        result: newest.as_ref().map(|x| x.result.clone()),
        checked_at: newest.as_ref().map(|x| util::rfc3339(&x.finished_at)),
        toolchain: b.toolchain.clone(),
        environment: r::Environment {
            id: b.environment_id.clone(),
            toolchain: Some(b.toolchain.clone()),
            packages: b.packages.clone(),
            image_digest: b.image_digest.clone(),
            verifier: None,
        },
        commit_url: p
            .repo_url
            .as_deref()
            .and_then(|repo| util::commit_url(repo, &b.commit)),
        recorded_at: util::rfc3339(&b.created_at),
        latest_commit: p.latest_commit.clone(),
        runs: r::BuildRuns {
            next_cursor: if more_runs {
                runs.last().map(|x| {
                    let key = theorems::RecentKey {
                        at: x.finished_at,
                        id: x.id,
                    };
                    cursor_encode('u', &key.encode())
                })
            } else {
                None
            },
            items: runs
                .iter()
                .map(|x| r::BuildRun {
                    verification: verification_ref(st, x.id),
                    result: x.result.clone(),
                    reason: x.reason.clone(),
                    started_at: util::rfc3339(&x.started_at),
                    finished_at: util::rfc3339(&x.finished_at),
                    environment: x.environment_id.clone(),
                    verifier: x.verifier_version.clone(),
                    kernels: kernels::from_json(&x.kernels)
                        .iter()
                        .map(|k| r::KernelBrief {
                            name: k.name.clone(),
                            verdict: k.verdict,
                            counts: k.counts,
                        })
                        .collect(),
                    declarations: x.declarations,
                    log_seq: x.log_seq,
                    fixture: x.fixture,
                })
                .collect(),
            total: runs_total,
        },
        theorems: r::BuildTheorems {
            next_cursor: if more {
                rows.last().map(|x| cursor_encode('b', &x.name))
            } else {
                None
            },
            items: rows.iter().map(|x| item(st, x)).collect(),
            total,
        },
    })
}

/// Keep the picked fields of a build: `fields` trims each theorem; `detail: concise` sends the
/// build's concise fields and a concise item for each theorem.
pub fn trim_build(pick: &Pick, v: &mut Value) {
    pick.apply(r::Build::shape(), v);
    if let Some(page) = v.get_mut("theorems") {
        pick.apply_in(TheoremItem::shape(), page, "items");
    }
}

/// What `GET /api/v1/projects/{slug}/builds/{commit}` takes.
#[derive(Deserialize, Default)]
pub struct BuildQuery {
    pub toolchain: Option<String>,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
    pub runs_cursor: Option<String>,
    pub fields: Option<String>,
}

/// `GET /api/v1/projects/{slug}/builds/{commit}`
pub async fn get_build(
    State(st): State<Shared>,
    Path((slug, commit)): Path<(String, String)>,
    ApiQuery(q): ApiQuery<BuildQuery>,
) -> ApiResult {
    let pick = Pick::fields(q.fields.as_deref(), TheoremItem::shape())?;
    let req = BuildRequest {
        project: &slug,
        commit: &commit,
        toolchain: q.toolchain.as_deref(),
        limit: q.limit,
        cursor: q.cursor.as_deref(),
        runs_cursor: q.runs_cursor.as_deref(),
    };
    picked(build_json(&st, &req).await?, &pick, trim_build)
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
pub async fn list_fields(
    State(st): State<Shared>,
    ApiQuery(q): ApiQuery<FieldsQuery>,
) -> ApiResult {
    let pick = fields_of(&q, r::Field::shape())?;
    picked(
        fields_json(&st).await?,
        &pick,
        trim_items::<r::Field>("items"),
    )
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
        body_error(
            e,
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
    let checked = |t: &submissions::CheckedTheorem| {
        let project = t.slug.split_once('/').map(|(p, _)| p).unwrap_or("");
        r::CheckedTheorem {
            theorem: theorem_ref(st, project, &t.name),
            status: t.status.clone(),
            checked_at: util::rfc3339(&t.checked_at),
            reason: not_listed_reason(&t.status),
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
pub async fn get_submission(
    State(st): State<Shared>,
    Path(id): Path<String>,
    ApiQuery(q): ApiQuery<FieldsQuery>,
) -> ApiResult {
    let pick = fields_of(&q, r::Submission::shape())?;
    let mut r = picked(
        submission_json(&st, &id).await?,
        &pick,
        trim_record::<r::Submission>,
    )?;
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
        body_error(
            e,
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

/// The state of the database, PISA, the queue and the log. Shared with MCP.
pub async fn status_json(st: &AppState) -> Result<r::Status, ApiError> {
    let q = registry::queue(&st.db).await?;
    let c = st.counts().await?;
    let pisa = st.pisa.health().await;
    let head = qlog::latest_head(&st.db).await?;
    Ok(r::Status {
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
        log_head: head.as_ref().map(|h| head_json(st, h)),
        fixtures: st.has_fixtures(),
    })
}

/// `GET /api/v1/status`
pub async fn status(State(st): State<Shared>) -> ApiResult {
    let mut resp = Json(status_json(&st).await?).into_response();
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

/// The body of `POST /api/v1/statements/find`: a statement, or one of its hashes. A key it does not
/// have is refused, as in the batch bodies, so that a typo such as `feilds` is not ignored. The
/// `GET` form reads the same struct from the query, where `known_params` refuses unknown names
/// first.
#[derive(Deserialize, Default, JsonSchema)]
#[serde(deny_unknown_fields)]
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
    pub fields: Option<FieldNames<r::MatchedItem>>,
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
    if statement.is_some_and(|s| s.contains('\0')) {
        return Err(ApiError::bad_request(
            "The statement holds a NUL character.",
            "Send the statement as Lean prints it; no Lean statement holds a NUL character.",
        ));
    }
    if statement.is_some_and(|s| s.len() > 20_000 && s.chars().count() > 20_000) {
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

/// `POST /api/v1/statements/find`. A read like `GET`: `read_limits` counts it.
pub async fn post_find_statement(
    State(st): State<Shared>,
    body: Result<Json<FindBody>, axum::extract::rejection::JsonRejection>,
) -> ApiResult {
    let Json(b) = body.map_err(|e| {
        body_error(
            e,
            "Send {\"statement\": \"...\"} or {\"type_sha256\": \"...\"} with Content-Type: application/json.",
        )
    })?;
    let pick = Pick::from_body(&b.fields, r::MatchedItem::shape())?;
    let m = find_statement_json(&st, &b).await?;
    let mut r = picked(m, &pick, trim_matches)?;
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(r)
}

/// `GET /api/v1/statements/find?statement=…` or `?type_sha256=…`
pub async fn get_find_statement(
    State(st): State<Shared>,
    ApiQuery(b): ApiQuery<FindBody>,
) -> ApiResult {
    let pick = Pick::from_body(&b.fields, r::MatchedItem::shape())?;
    picked(find_statement_json(&st, &b).await?, &pick, trim_matches)
}

/// A statement, or a hash of one, as a statement batch asks it.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StatementQuery {
    /// A Lean statement of at most 20,000 characters, with or without `theorem name`, such as
    /// `theorem t (n : ℕ) : n + 0 = n`. A longer one answers its own item's error; the schema
    /// states no `maxLength`, so that MCP's argument check does not refuse the whole batch for it.
    pub statement: Option<String>,
    /// SHA-256 of the exported type, 64 hexadecimal digits, as theorem records give it.
    #[schemars(regex(pattern = r"^[0-9a-fA-F]{64}$"))]
    pub type_sha256: Option<String>,
    /// SHA-256 of the statement: its type and every definition it uses, as theorem records give it.
    #[schemars(regex(pattern = r"^[0-9a-fA-F]{64}$"))]
    pub statement_sha256: Option<String>,
}

/// The body of `POST /api/v1/statements/find/batch`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StatementBatchBody {
    /// 1 to 50 statements, each a statement or a hash.
    #[schemars(length(min = 1, max = 50))]
    pub statements: Vec<StatementQuery>,
    /// Similar statements per answer: 1 to 50, 3 by default.
    #[schemars(range(min = 1, max = 50))]
    pub limit: Option<i64>,
    /// The fields of each theorem, as for `POST /api/v1/statements/find`. Every field when left
    /// out.
    pub fields: Option<FieldNames<r::MatchedItem>>,
}

/// Similar statements per answer of a batch when the caller names no limit: fewer than alone, so
/// that 50 answers stay a size an agent can read.
pub const BATCH_SIMILAR: i64 = 3;

/// "Has this been proved already?" for up to 50 statements, one answer per statement in the same
/// order: its matches, or an error for a statement QED cannot look up. Each statement runs the
/// lookup `find_statement` runs, one after the other. Shared with MCP.
pub async fn statement_batch(
    st: &AppState,
    statements: &[StatementQuery],
    limit: Option<i64>,
    via: Via,
    ip: &str,
) -> Result<(r::StatementBatch, Decision), ApiError> {
    batch_size(
        statements.len(),
        BATCH_STATEMENTS,
        "statements",
        "{\"statement\": \"theorem t (n : ℕ) : n + 0 = n\"}",
    )?;
    let limit = match limit {
        None => BATCH_SIMILAR,
        Some(n) if (1..=50).contains(&n) => n,
        Some(n) => {
            return Err(ApiError::bad_request(
                format!("limit {n} is out of range."),
                format!("Use a limit from 1 to 50, or leave it out for {BATCH_SIMILAR}."),
            ));
        }
    };
    let d = charge(st, ip, statements.len(), via)?;
    let mut items = Vec::with_capacity(statements.len());
    for q in statements {
        let b = FindBody {
            statement: q.statement.clone(),
            type_sha256: q.type_sha256.clone(),
            statement_sha256: q.statement_sha256.clone(),
            limit: Some(limit),
            fields: None,
        };
        items.push(match find_statement_json(st, &b).await {
            Ok(m) => r::StatementAnswer::Found(Box::new(m)),
            Err(e) if e.code == "bad_request" => r::StatementAnswer::Refused(r::ItemError {
                error: e.detail(via),
            }),
            Err(e) => return Err(e),
        });
    }
    Ok((r::StatementBatch { items }, d))
}

/// `POST /api/v1/statements/find/batch`
pub async fn post_statement_batch(
    State(st): State<Shared>,
    Peer(peer): Peer,
    headers: HeaderMap,
    body: Result<Json<StatementBatchBody>, axum::extract::rejection::JsonRejection>,
) -> ApiResult {
    let Json(b) = body.map_err(|e| {
        body_error(
            e,
            "Send {\"statements\": [{\"statement\": \"theorem t (n : ℕ) : n + 0 = n\"}]} with Content-Type: application/json, and limit or fields if you want.",
        )
    })?;
    let pick = Pick::from_body(&b.fields, r::MatchedItem::shape())?;
    let ip = client_ip(&headers, peer, st.cfg.trust_proxy);
    let (batch, d) = statement_batch(&st, &b.statements, b.limit, Via::Api, &ip).await?;
    if pick == Pick::Full {
        return uncached(batch, &d);
    }
    let mut v = json_of(batch)?;
    trim_statement_batch(&pick, &mut v);
    uncached(v, &d)
}
