//! The REST API, `/api/v1`. JSON in and out; every error is
//! `{"error": {"code", "message", "next"}}` with a status that matches the code.

use axum::Json;
use axum::extract::{MatchedPath, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use qed_core::read::statement::MAX_STATEMENT_BYTES;
use qed_core::read::{
    self, fields, kernels, library_replay, log as qlog, registry, runs, search, stats, suggest,
    theorems, verifications,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::net::{Peer, client_ip};
use crate::pages::run::head_valid;
use crate::ratelimit::{self, Decision};
use crate::responses as r;
use crate::state::{AppState, Shared};
use crate::util;

/// An API error.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub next: String,
    pub fields: Vec<r::FieldError>,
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
    /// [`ApiError::limited`] for a limit of the account the request's credential belongs to.
    pub fn account_limited(d: &Decision, what: &str) -> ApiError {
        let mut e = ApiError::limited(d, what);
        e.message = format!(
            "This account has used its {} {what} for this window.",
            d.limit
        );
        e.next = format!(
            "Wait {} seconds, then send the request again. GET /api/v1/account/limits shows this account's limits and what it used.",
            d.reset.max(1)
        );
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

fn ok(v: impl Serialize) -> ApiResult {
    let mut r = Json(v).into_response();
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=30"),
    );
    Ok(r)
}

/// Count each request against its limit and add the rate-limit headers to its response. A
/// request with a current credential counts against its account, at the account's limit
/// (`GET /api/v1/account/limits`), whatever its method. Any other read counts against its address.
pub async fn read_limits(
    State(st): State<Shared>,
    Peer(peer): Peer,
    req: Request,
    next: Next,
) -> Response {
    let ip = client_ip(req.headers(), peer, st.cfg.trust_proxy);
    let account = match st.callers.account(&st, req.headers(), &ip).await {
        Ok(account) => account,
        Err(e) => return e.into_response(),
    };
    if let Some(account) = account {
        // A read also counts against its address, as before, unless the account was raised.
        let reads = (req.method() == Method::GET || req.method() == Method::HEAD).then_some((
            ratelimit::READ,
            ip.as_str(),
            "reads a minute",
        ));
        let counted = crate::account_limits::request(
            &st,
            account,
            qed_core::db::account_limits::Limit::ApiRequestsPerMinute,
            reads,
        )
        .await;
        return match counted {
            Ok(d) => {
                let mut resp = next.run(req).await;
                // Even a public record now carries one account's remaining allowance.
                // Keep the handler's stricter policies and never share these headers.
                if resp
                    .headers()
                    .get_all(header::CACHE_CONTROL)
                    .iter()
                    .filter_map(|v| v.to_str().ok())
                    .flat_map(|v| v.split(','))
                    .any(|v| v.trim().eq_ignore_ascii_case("public"))
                {
                    resp.headers_mut().insert(
                        header::CACHE_CONTROL,
                        HeaderValue::from_static("private, no-store"),
                    );
                }
                with_limit_headers(resp, &d)
            }
            Err(limited) => limited.into_response(),
        };
    }
    if req.method() == Method::GET || req.method() == Method::HEAD {
        let d = st.limiter.hit(ratelimit::READ, &ip);
        if !d.allowed {
            return ApiError::limited(&d, "reads a minute").into_response();
        }
        return with_limit_headers(next.run(req).await, &d);
    }
    next.run(req).await
}

/// The rate-limit headers of `d`, unless the handler set its own: a draft refused for its hourly
/// limit says when that limit resets.
fn with_limit_headers(mut resp: Response, d: &Decision) -> Response {
    if resp.headers().contains_key("ratelimit-limit") {
        return resp;
    }
    for (k, v) in d.headers() {
        if let Ok(v) = HeaderValue::from_str(&v) {
            resp.headers_mut().insert(k, v);
        }
    }
    resp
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
    ("/feed", &["tab", "after"]),
    ("/native/search", &["q", "status", "limit", "cursor"]),
    ("/native/projects/{project}/drafts", &["fresh"]),
    ("/suggest", &["q", "project"]),
    (
        "/packages/resolve",
        &[
            "repository",
            "commit",
            "subdirectory",
            "toolchain_manifest_sha256",
            "build_profile_sha256",
            "limit",
        ],
    ),
    (
        "/packages/{manifest}/{transport}/objects/{kind}",
        &[
            "path",
            "module",
            "input_hash",
            "lake_hash",
            "verification_id",
            "attestation_sha256",
            "observer",
            "target",
        ],
    ),
    ("/checks", &["state", "cursor", "limit"]),
    ("/modules/{key}", &["verification_id"]),
    ("/modules/{key}/compiled", &["verification_id"]),
    (
        "/verification-batches/{id}/items/{item}/verification",
        &["verification_id", "report"],
    ),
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

pub(crate) fn cursor_encode(kind: char, key: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("{kind}:{key}"))
}

/// The key inside a cursor of `kind`: `s` for ranked search results, `n` for lists by first
/// verification, `r` for lists by last run.
pub(crate) fn cursor_decode(c: Option<&str>, kind: char) -> Result<Option<String>, ApiError> {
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
    /// field's count for a list.
    pub total: Option<i64>,
    /// True when more theorems match the words than QED ranked.
    pub capped: bool,
    /// True when no theorem matched every word, and these match some of them.
    pub partial: bool,
    /// The query searched instead of `q`, with misspelt words corrected.
    pub corrected: Option<String>,
    pub sort: Option<theorems::Sort>,
    pub next_cursor: Option<String>,
}

/// What a caller asked for, as the REST API and the MCP tools receive it.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ListRequest {
    pub q: Option<String>,
    pub field: Option<String>,
    pub status: Option<String>,
    pub sort: Option<String>,
    pub first_verified_after: Option<String>,
    pub verified_after: Option<String>,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
    /// `true` searches `q` only as written, without correcting a misspelt word.
    pub as_typed: Option<String>,
}

/// The parameters `GET /api/v1/theorems` takes.
pub const LIST_PARAMS: &[&str] = &[
    "q",
    "as_typed",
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

/// The project slug a caller named, in any letter case, or a 404 that suggests near slugs.
pub async fn resolve_project(st: &AppState, slug: &str) -> Result<String, ApiError> {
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
        format!("{hint}Search for the theorem with GET /api/v1/theorems?q=."),
    )
    .mcp(format!(
        "{hint}Call search_theorems with the theorem's name."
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
    let chars = q.chars().count();
    if chars > search::QUERY_CHARS {
        return Err(ApiError::bad_request(
            format!(
                "The query has {chars} characters; search takes at most {}.",
                search::QUERY_CHARS
            ),
            "Shorten q to a name or a few words, or send a Lean statement to POST /api/v1/statements/find.",
        )
        .mcp("Shorten query to a name or a few words, or call find_statement with a Lean statement."));
    }
    if let Some(s) = some(&req.status)
        && !read::LISTED.contains(&s)
    {
        return Err(ApiError::bad_request(
            format!("status {s} is not listed."),
            "Use verified or conditional. Pending and failed theorems are not listed.",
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
    let cursor = some(&req.cursor);
    if !q.is_empty() && sort.is_none() {
        let filters = search::Filters {
            field: field.map(fields::matching_ids),
            status: some(&req.status).map(String::from),
            first_verified_after,
            verified_after,
            ..Default::default()
        };
        let after = match cursor_decode(cursor, 's')? {
            Some(k) => Some(search::SearchKey::decode(&k).ok_or_else(bad_cursor)?),
            None => None,
        };
        let as_typed = match some(&req.as_typed) {
            None | Some("false") => false,
            Some("true") => true,
            Some(v) => {
                return Err(ApiError::bad_request(
                    format!("as_typed {v} is not true or false."),
                    "Pass as_typed=true to search q only as written, or leave it out.",
                ));
            }
        };
        let r = search::search_as(&st.db, &q, &filters, after, limit, !as_typed).await?;
        return Ok(TheoremPage {
            total: Some(r.total),
            capped: r.capped,
            partial: r.partial,
            corrected: r.corrected,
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
        fields: field.map(fields::matching_ids),
        status: some(&req.status).map(String::from),
        first_verified_after,
        verified_after,
        ..Default::default()
    };
    let rows = theorems::recent_page(&st.db, &filter, sort, after, limit + 1).await?;
    let more = rows.len() as i64 > limit;
    let rows: Vec<_> = rows.into_iter().take(limit as usize).collect();
    let dated = first_verified_after.is_some() || verified_after.is_some();
    let total = match (field, some(&req.status), dated) {
        (Some(f), None, false) => Some(stats::field(&st.db, f).await?),
        (None, None, false) => st.counts().await.ok().map(|c| c.verified + c.conditional),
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
        corrected: None,
        partial: false,
        sort: Some(sort),
    })
}

pub(crate) fn bad_cursor() -> ApiError {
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
        corrected_query: page.corrected.clone(),
        next_cursor: page.next_cursor.clone(),
        note: None,
    }
}

pub(crate) fn limit_of(l: Option<i64>, default: i64) -> Result<i64, ApiError> {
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
    /// The theorem's page on the site, from its project's address and its name, such as
    /// `/leanprover-community/mathlib4/Nat.Prime.two_le`. `url` is this path on QED's origin, and
    /// `GET /api/v1/theorems/by-path` followed by this path returns the theorem.
    pub path: String,
    pub url: String,
    pub api_url: String,
    #[schemars(extend("enum" = ["verified", "conditional", "failed", "pending", "incomplete", "unchecked", "open"]))]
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
}

/// Where a reused build step's module came from (ADR 0023). A public run reuses only public
/// records, so the earlier run's pages are public too.
pub fn reused_from(st: &AppState, s: &runs::Step) -> Option<r::ReusedFrom> {
    let (attestation_sha256, verification) = s.reused_from()?;
    Some(reused_from_ref(st, attestation_sha256, verification))
}

fn reused_from_ref(
    st: &AppState,
    attestation_sha256: String,
    verification: Option<Uuid>,
) -> r::ReusedFrom {
    r::ReusedFrom {
        attestation_sha256,
        verification,
        url: verification.map(|v| st.cfg.url(&qed_core::address::run_path(v))),
        api_url: verification.map(|v| st.cfg.url(&format!("/api/v1/verifications/{v}"))),
    }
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
    /// The theorem's page on the site, from its project's address and its name, such as
    /// `/leanprover-community/mathlib4/Nat.Prime.two_le`. `url` is this path on QED's origin, and
    /// `GET /api/v1/theorems/by-path` followed by this path returns the theorem.
    pub path: String,
    pub url: String,
    pub api_url: String,
}

pub fn verification_ref(st: &AppState, id: Uuid) -> VerificationRef {
    VerificationRef {
        id,
        url: st.cfg.url(&qed_core::address::run_path(id)),
        api_url: st.cfg.url(&format!("/api/v1/verifications/{id}")),
    }
}

/// A reference to theorem `name` of the project with slug `project` and address `address`: its
/// page at the address, its record in the API by slug.
pub fn theorem_ref(st: &AppState, project: &str, address: &str, name: &str) -> TheoremRef {
    let path = qed_core::address::theorem_path(address, name);
    TheoremRef {
        project: project.to_string(),
        name: name.to_string(),
        slug: format!("{project}/{name}"),
        url: st.cfg.url(&path),
        path,
        api_url: st.cfg.url(&format!(
            "/api/v1/theorems/{}/{}",
            util::seg(project),
            util::seg(name)
        )),
    }
}

pub fn item(st: &AppState, r: &theorems::TheoremRow) -> TheoremItem {
    let ks = kernels::from_json(r.kernels.as_ref().unwrap_or(&Value::Null));
    let tally = kernels::tally(&ks);
    let at = theorem_ref(st, &r.project_slug, &r.project_address, &r.name);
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
        path: at.path,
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
    }
}

/// What `GET /api/v1/suggest` takes.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SuggestRequest {
    pub q: Option<String>,
    /// A project's address: suggest only from its results.
    pub project: Option<String>,
}

/// `GET /api/v1/suggest`: what to offer while someone types `q`. The site's search fields read it.
pub async fn suggest(
    State(st): State<Shared>,
    ApiQuery(req): ApiQuery<SuggestRequest>,
) -> ApiResult {
    let project = match some(&req.project) {
        Some(a) => Some(
            registry::project_at(&st.db, a)
                .await?
                .map(|id| (id, a.to_string()))
                .ok_or_else(|| {
                    ApiError::not_found(
                        format!("No public project has the address {a}."),
                        "Give the address from the project's page, such as leanprover-community/mathlib4, or leave project out.",
                    )
                })?,
        ),
        None => None,
    };
    ok(suggest_json(&st, req.q.as_deref().unwrap_or(""), project).await?)
}

/// Fields and areas whose names contain every word of `q` at the start of a word, most specific
/// first: `number th` finds Number theory.
pub fn fields_for(q: &str) -> Vec<&'static fields::Field> {
    let words: Vec<String> = q
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() || q.trim().chars().count() < 3 {
        return vec![];
    }
    let mut out: Vec<&'static fields::Field> = fields::FIELDS
        .iter()
        .filter(|f| {
            let name = f.name.to_lowercase();
            let parts: Vec<&str> = name.split(|c: char| !c.is_alphanumeric()).collect();
            words
                .iter()
                .all(|w| parts.iter().any(|p| p.starts_with(w.as_str())))
        })
        .collect();
    out.sort_by_key(|f| (f.is_top(), f.name.len()));
    out.truncate(2);
    out
}

/// The suggestions for `q` as the API returns them.
/// With `project` (its id and address), every suggestion is from that project and each search
/// stays in it.
pub async fn suggest_json(
    st: &AppState,
    q: &str,
    project: Option<(uuid::Uuid, String)>,
) -> Result<r::Suggestions, ApiError> {
    let q: String = q.chars().take(120).collect();
    let popular = st.popular_searches().await;
    let found = suggest::suggest(&st.db, &q, &popular, project.as_ref().map(|p| p.0)).await?;
    let trimmed = q.trim();
    let within = project
        .as_ref()
        .map(|p| format!("&project={}", util::q(&p.1)))
        .unwrap_or_default();
    let explore = |query: &str| {
        st.cfg
            .url(&format!("/explore?q={}{within}", util::q(query)))
    };
    Ok(r::Suggestions {
        q: trimmed.to_string(),
        completions: found
            .completions
            .into_iter()
            .map(|c| r::Completion {
                url: explore(&c),
                q: c,
            })
            .collect(),
        theorems: found
            .theorems
            .into_iter()
            .map(|t| r::NameSuggestion {
                url: st.cfg.url(&qed_core::address::theorem_path(
                    &t.project_address,
                    &t.name,
                )),
                project_name: crate::pages::profile::overview::project_name(
                    "",
                    &t.project_name,
                    t.repo_url.as_deref(),
                    true,
                ),
                project: t.project,
                name: t.name,
                status: t.status,
                used_by: t.used_by,
            })
            .collect(),
        fields: fields_for(trimmed)
            .into_iter()
            .map(|f| r::FieldSuggestion {
                id: f.id,
                name: f.name,
                url: st.cfg.url(&format!("/explore?field={}", util::q(f.id))),
            })
            .collect(),
        statement_search: crate::pages::search::looks_like_statement(trimmed).then(|| {
            st.cfg.url(&format!(
                "/search?mode=statement&statement={}",
                util::q(trimmed)
            ))
        }),
    })
}

/// `GET /api/v1/theorems`
pub async fn list_theorems(
    State(st): State<Shared>,
    ApiQuery(q): ApiQuery<ListRequest>,
) -> ApiResult {
    let page = theorem_page(&st, &q, 20).await?;
    ok(page_json(&st, &page))
}

/// The full JSON of a theorem, shared with MCP.
pub async fn theorem_json(
    st: &AppState,
    project: &str,
    name: &str,
) -> Result<r::TheoremRecord, ApiError> {
    let p = resolve_project(st, project).await?;
    let Some(t) = theorems::detail(&st.db, &format!("{p}/{name}")).await? else {
        return Err(no_theorem(st, &p, name).await?);
    };
    record_json(st, t).await
}

/// What to say when project `project` (a slug) has no theorem `name`: the names nearest to it.
async fn no_theorem(st: &AppState, project: &str, name: &str) -> Result<ApiError, ApiError> {
    let near = nearby(st, Some(project), name).await?;
    let hint = match near.first() {
        Some(n) => format!("Did you mean {}? ", n["name"].as_str().unwrap_or("")),
        None => String::new(),
    };
    Ok(ApiError::not_found(
        format!("QED has no theorem {name} in {project}."),
        format!(
            "{hint}Search with GET /api/v1/theorems?q={}. QED keeps a record of every theorem it has run, listed or not.",
            util::q(name)
        ),
    )
    .mcp(format!("{hint}Call search_theorems with query \"{name}\"."))
    .suggest(near))
}

/// The full JSON of the theorem whose page is at `path`: a page path such as
/// `leanprover-community/mathlib4/Nat.Prime.two_le`, with or without its leading `/`, or the
/// page's whole URL. It resolves as the site does (`qed_core::read::resolve`). Shared with MCP.
pub async fn theorem_json_at(st: &AppState, path: &str) -> Result<r::TheoremRecord, ApiError> {
    use qed_core::read::resolve::{Resolved, resolve};
    let given = path.trim();
    let example = "leanprover-community/mathlib4/Nat.Prime.two_le";
    // A whole URL counts on QED's host in any of the spellings the site answers on.
    let path = match util::own_page(st, given) {
        util::Page::Own(path) => path,
        util::Page::Elsewhere => {
            return Err(ApiError::not_found(
                format!("{given} is not an address on QED."),
                format!(
                    "Give a theorem page's address on {}, or its path such as {example}.",
                    st.cfg.origin
                ),
            )
            .mcp(format!(
                "Give path as a theorem page's address, such as {example}, or call search_theorems."
            )));
        }
        util::Page::NotUrl => given,
    };
    let path = path.split(['?', '#']).next().unwrap_or("");
    let path = path.trim_start_matches('/');
    let not_found = |message: String| {
        ApiError::not_found(
            message,
            format!("A path is a theorem page's address without the origin, such as {example}; search results give it as path. Search with GET /api/v1/theorems?q=."),
        )
        .mcp(format!("Give path as a theorem page's address, such as {example}, or call search_theorems."))
    };
    let segments = util::segments(path).unwrap_or_default();
    let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
    match resolve(&st.db, &parts).await? {
        Some(Resolved::Theorem {
            project_id, name, ..
        }) => match theorems::detail_by_project(&st.db, project_id, &name).await? {
            Some(t) => record_json(st, t).await,
            None => {
                let slug: String = sqlx::query_scalar("select slug from projects where id = $1")
                    .bind(project_id)
                    .fetch_one(&st.db)
                    .await?;
                Err(no_theorem(st, &slug, &name).await?)
            }
        },
        Some(Resolved::Project { address, .. } | Resolved::ProjectRuns { address, .. }) => {
            Err(not_found(format!(
                "/{path} is the page of the project {address}, not of a theorem."
            )))
        }
        None => match native_release_at(st, &parts).await? {
            // QED projects are private until a release is published, so the resolver does not
            // find them; their theorems are read through the native release API.
            Some(release) => Err(ApiError::not_found(
                format!("/{path} is a theorem of a QED release, which the theorem records do not hold."),
                format!("Read it with GET /api/v1/native/releases/{release}, or search with GET /api/v1/native/search?q=."),
            )
            .mcp(format!("Call search_native_proofs with the theorem's name, or read GET /api/v1/native/releases/{release}."))),
            None => Err(not_found(format!("QED has no page at /{path}."))),
        },
    }
}

/// The latest public release of the QED project that a theorem path `/{handle}/{project}/{name}`
/// names, if it has one.
async fn native_release_at(st: &AppState, parts: &[&str]) -> Result<Option<Uuid>, ApiError> {
    let [first, project, _, ..] = parts else {
        return Ok(None);
    };
    let Some(owner) = qed_core::address::address_of_path(first) else {
        return Ok(None);
    };
    let address = format!("{owner}/{project}");
    Ok(qed_core::db::native::release_at(&st.db, &address, None).await?)
}

/// The full JSON of theorem record `t`.
async fn record_json(
    st: &AppState,
    t: theorems::TheoremDetail,
) -> Result<r::TheoremRecord, ApiError> {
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
    let at = theorem_ref(st, &t.project_slug, &t.project_address, &t.name);
    let (doi, reviews) = match &t.statement_sha256 {
        Some(h) if listed => (
            read::trust::theorem_doi(&st.db, t.id, h).await?,
            read::trust::model_reviews(&st.db, t.id, h).await?,
        ),
        _ => (None, vec![]),
    };
    let library = crate::library::of_run(
        &st.db,
        t.packages.as_ref(),
        t.verification_id,
        t.status == "unchecked",
    )
    .await?;
    let environment_id = t.environment_id.as_deref().unwrap_or_default();
    // What QED took as given under a listed theorem's run, said where the verdict is.
    let library_note = crate::library::listed_note(environment_id, &library)
        .map(|n| format!(" {n}"))
        .unwrap_or_default();
    let note = match t.status.as_str() {
        "unchecked" if library == read::verifications::RunLibrary::WithoutBasis => {
            crate::library::UNCHECKED_API.to_string()
        }
        "verified" | "conditional" if disproof => format!(
            "This is a disproof of {}: QED checked the solution's theorem, which states the negation of {}'s statement, as `statement` shows. It did not check whether any statement means what its authors or any informal text say.{library_note}",
            t.name, t.name
        ),
        "verified" | "conditional" => format!(
            "QED checked this Lean statement. It did not check whether the statement means what its authors or any informal text say.{library_note}"
        ),
        "failed" => match (&t.last_verified_at, &t.finished_at) {
            (Some(passed), Some(failed)) if t.first_verified_at.is_some() => format!(
                "QED verified this theorem on {}. A re-check of the same source in the same environment on {} did not pass, so QED no longer lists it. The run says which step failed.",
                util::rfc3339(passed),
                util::rfc3339(failed)
            ),
            _ => "QED's latest run of this theorem did not pass, so it is not listed. The run says which step failed.".to_string(),
        },
        "open" => "An open statement: its proof is sorry. Lean's kernels accept the declaration with sorry, so the statement is well formed, but nothing proves it. QED does not count it as verified.".to_string(),
        "incomplete" => "The proof uses sorry, so QED does not list this theorem.".to_string(),
        "unchecked" => {
            "Fewer kernels accepted this theorem than QED's listing rule needs (docs/verification.md), so it is not listed. The run shows each kernel's verdict.".to_string()
        }
        _ => "QED has not finished a run of this theorem, so it is not listed.".to_string(),
    };
    // Only a pair's run builds challenge modules, so only a pair's can have reused one.
    let reused_modules = match t.verification_id {
        // A pair's record has a polarity; a project's theorem has none.
        Some(v) if t.kind.as_deref() == Some("pair") || t.polarity.is_some() => {
            read::verifications::reused_modules(&st.db, v).await?
        }
        _ => vec![],
    }
    .into_iter()
    .map(|m| r::ReusedModule {
        module: m.module,
        reused_from: reused_from_ref(st, m.attestation_sha256, m.verification),
    })
    .collect();
    let (reported_credit, published_from) = match t.candidate_id {
        Some(c) => published(st, c).await?,
        None => (Vec::new(), None),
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
        path: at.path.clone(),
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
            url: st.cfg.url(&qed_core::address::run_path(id)),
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
            .or_else(|| t.module.as_deref().map(util::module_file))
            .map(|f| t.repo_file(&f)),
        line: t.line,
        source_url: match (&t.repository(), &t.commit(), &t.module) {
            (Some(r), Some(c), Some(m)) => util::source_url(
                r,
                c,
                &t.repo_file(&t.file.clone().unwrap_or_else(|| util::module_file(m))),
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
            library: crate::library::json(environment_id, &library),
        },
        commit: t.commit(),
        pair_files: t.candidate_upstream.as_ref().map(|up| r::PairFiles {
            statement: pair_file(up, "statement_path"),
            proof: pair_file(up, "proof_path"),
        }),
        credit: t.candidate_credit.as_ref().map(|c| r::Credit {
            as_recorded_by_repository: c.clone(),
            note: "The repository's own record. QED did not check it.",
        }),
        reported_credit,
        published_from,
        repository: r::Repository {
            name: t.project_name.clone(),
            url: t.repository(),
            owner_url: qed_core::read::owners::of(t.project_repo_url.as_deref())
                .map(|(_, path)| st.cfg.url(&path)),
            homepage: t.project_homepage.clone(),
            licence: t.project_licence.clone(),
        },
        uses_listed: deps
            .iter()
            .filter(|d| d.name != t.name)
            .map(|d| theorem_ref(st, &d.project_slug, &d.project_address, &d.name))
            .collect(),
        uses,
        used_by: r::UsedBy {
            total: dep_total,
            total_is_lower_bound: dep_total >= theorems::DEPENDENTS_CAP,
            items: dependents
                .iter()
                .map(|d| theorem_ref(st, &d.project_slug, &d.project_address, &d.name))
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
        reused_modules,
        badge: st.cfg.url(&format!("/badge{}.svg", at.path)),
    })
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
    let name: String = name.chars().take(search::QUERY_CHARS).collect();
    let r = search::search(&st.db, &name, &filters, None, 3).await?;
    Ok(r.rows
        .iter()
        .map(|x| {
            json!(theorem_ref(
                st,
                &x.project_slug,
                &x.project_address,
                &x.name
            ))
        })
        .collect())
}

/// `GET /api/v1/theorems/{project}/{name}`
pub async fn get_theorem(
    State(st): State<Shared>,
    Path((project, name)): Path<(String, String)>,
) -> ApiResult {
    ok(theorem_json(&st, &project, &name).await?)
}

/// `GET /api/v1/theorems/by-path/{path}`: the theorem whose page is at `path`, the page path
/// without its leading `/`. The path is read from the request as it came, so an encoded `/` in a
/// name stays part of the name.
pub async fn get_theorem_by_path(
    State(st): State<Shared>,
    axum::extract::OriginalUri(uri): axum::extract::OriginalUri,
) -> ApiResult {
    let path = uri
        .path()
        .strip_prefix("/api/v1/theorems/by-path/")
        .unwrap_or("");
    ok(theorem_json_at(&st, path).await?)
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
    let publication = qed_core::db::batch_publications::record_of(&st.db, v.id)
        .await?
        .map(|(record, record_sha256)| r::PublicationEvidence {
            record,
            record_sha256,
        });
    let library = match sealed {
        true => crate::library::of_run(&st.db, v.packages.as_ref(), Some(v.id), false).await?,
        false => read::verifications::RunLibrary::None,
    };
    // An unsealed run has no verdicts yet: its kernel steps say how far each kernel has got.
    let ks = if sealed {
        kernels::from_json(&v.kernels)
    } else {
        vec![]
    };
    Ok(r::VerificationRecord {
        id: v.id,
        url: st.cfg.url(&qed_core::address::run_path(v.id)),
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
            library: crate::library::json(
                v.environment_id.as_deref().unwrap_or_default(),
                &library,
            ),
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
                reused_from: reused_from(st, s),
            })
            .collect(),
        declarations: v.declarations,
        attestation_sha256: v.attestation_sha256.clone(),
        attestation: v.attestation.clone(),
        publication,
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

/// The reported credit and the confirmed source of a published item's public candidate (ADR
/// 0045); nothing for any other candidate.
pub async fn published(
    st: &AppState,
    candidate: Uuid,
) -> Result<(Vec<r::ReportedCredit>, Option<r::PublishedFrom>), sqlx::Error> {
    use qed_core::db::batch_publications as p;
    let credit = p::credits(&st.db, candidate)
        .await?
        .into_iter()
        .map(|c| r::ReportedCredit {
            url: (c.provider == "github" && qed_core::read::owners::valid_login(&c.handle))
                .then(|| format!("https://github.com/{}", c.handle)),
            claimed_by_url: c
                .claimed_by
                .as_ref()
                .map(|h| st.cfg.url(&qed_core::read::owners::page(h))),
            provider: c.provider,
            handle: c.handle,
            reported_by: c.reported_by,
        })
        .collect();
    let from = p::confirmed_source(&st.db, candidate).await?.map(|s| {
        let file = |path: &str| util::source_url(&s.repository, &s.commit, path, None);
        r::PublishedFrom {
            licence_url: s.licence_path.as_deref().and_then(file),
            notice: match (&s.notice_path, &s.notice_text) {
                (Some(path), Some(text)) => Some(r::RepositoryNotice {
                    url: file(path),
                    path: path.clone(),
                    text: text.clone(),
                }),
                _ => None,
            },
            checked_at: s.checked_at.as_ref().map(util::rfc3339),
            licence: s.licence.clone(),
            repository: s.repository.clone(),
            commit: s.commit.clone(),
        }
    });
    Ok((credit, from))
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

/// The spec a run checked: the candidate's, as the worker read it, with the source, external id
/// and origin the run's attestation names. They differ for a published batch item, whose public
/// verification carries the batch's run (ADR 0045); a witness that runs this spec then reproduces
/// the attested subject.
fn spec_of(v: &verifications::Verification) -> Option<Value> {
    let mut spec = v
        .candidate_payload
        .as_ref()
        .and_then(|p| p.get("spec"))
        .filter(|s| s.is_object())
        .cloned()?;
    let subject = v
        .attestation
        .get("subject")
        .filter(|s| s.get("kind").and_then(Value::as_str) == Some("pair"));
    if let (Some(subject), Some(map)) = (subject, spec.as_object_mut())
        && map.get("kind").and_then(Value::as_str) == Some("pair")
    {
        for key in ["source", "external_id"] {
            if let Some(value) = subject.get(key) {
                map.insert(key.into(), value.clone());
            }
        }
        match subject.get("origin").filter(|o| !o.is_null()) {
            Some(origin) => {
                map.insert("origin".into(), origin.clone());
            }
            None => {
                map.remove("origin");
            }
        }
    }
    Some(spec)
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
        public_key_url: st.cfg.url(&crate::pages::keys::key_path(&h.key_id)),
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
            "Call GET /api/v1/verifications/{id} for the available step indices.",
        )
        .mcp("Call get_verification for the available step indices."));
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
        hash: "entry_sha256 = SHA-256 of the JSON {\"attestation_sha256\":…,\"prev\":…,\"seq\":…} with sorted keys and no whitespace. Each entry's prev is the entry_sha256 of the entry before it. An entry that seals a publication holds the SHA-256 of the publication record its verification shows, and that record names the attestation.",
    })
}

pub fn entry_json(e: &qlog::Entry) -> r::LogEntry {
    r::LogEntry {
        seq: e.seq,
        prev: e.prev.clone(),
        attestation_sha256: e.attestation_sha256.clone(),
        seals: if e.publication {
            "publication"
        } else {
            "attestation"
        },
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
                page: st.cfg.url(&format!("/explore?field={}", f.id)),
            })
            .collect(),
    })
}

/// Every Lean release QED serves or was asked for. Shared with MCP.
pub async fn toolchains_json(st: &AppState) -> Result<r::ToolchainList, ApiError> {
    use qed_core::read::toolchains::{self as tc, State};
    let rows = tc::list(&st.db).await?;
    Ok(r::ToolchainList {
        toolchains: rows
            .into_iter()
            .map(|t| r::ToolchainItem {
                toolchain: t.toolchain,
                version: t.version,
                state: match t.state {
                    State::Serving => r::ToolchainState::Serving,
                    State::Onboarding => r::ToolchainState::Onboarding,
                    State::Requested => r::ToolchainState::Requested,
                    State::Dormant => r::ToolchainState::Dormant,
                    State::Unsupported => r::ToolchainState::Unsupported,
                },
                reason: t.reason,
                kernel_profile: t.kernel_profile,
                kernels: t
                    .kernels
                    .into_iter()
                    .map(|k| r::KernelItem {
                        name: k.name,
                        version: k.version,
                        family: k.family,
                        counts: k.counts,
                        own: k.own,
                    })
                    .collect(),
                accounts_asking: t.accounts_asking,
                accounts_needed: t.accounts_needed,
                listed: t.listed,
                last_run: t
                    .last_run
                    .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
            })
            .collect(),
        wanted_at_accounts: tc::WANTED_AT_ACCOUNTS,
        window_days: tc::WINDOW_DAYS,
        min_account_age_days: tc::MIN_ACCOUNT_AGE_DAYS,
    })
}

/// `GET /api/v1/toolchains`
pub async fn list_toolchains(State(st): State<Shared>) -> ApiResult {
    ok(toolchains_json(&st).await?)
}

/// `GET /api/v1/fields`
pub async fn list_fields(State(st): State<Shared>) -> ApiResult {
    ok(fields_json(&st).await?)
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
    let head = qlog::latest_head(&st.db).await?;
    let replays = library_replay::status(&st.db).await?;
    let indexnow = st.cfg.indexnow_enabled && st.cfg.indexnow_key.is_some();
    // The queue is read only while pages are sent, as in /metrics: switched off, it only grows.
    let (queued, oldest) = if indexnow {
        qed_core::db::indexnow::backlog(&st.db).await?
    } else {
        (0, 0.0)
    };
    let mut resp = Json(r::Status {
        database: "ok",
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
            verify: verify_queue_json(&q.verify, &q.interactive),
        },
        workers: q
            .workers
            .iter()
            .map(|(w, t)| r::Worker {
                name: w.clone(),
                last_locked_at: util::rfc3339(t),
            })
            .collect(),
        runs: r::Runs {
            last_hour: run_counts_json(&q.runs.last_hour),
            last_day: run_counts_json(&q.runs.last_day),
            running: q.runs.running,
            last_finished_at: q.runs.last_finished_at.as_ref().map(util::rfc3339),
        },
        worker_starts: r::WorkerStarts {
            last_hour: q.worker_starts.last_hour,
            last_day: q.worker_starts.last_day,
            first_seen: q
                .worker_starts
                .first_seen
                .iter()
                .map(util::rfc3339)
                .collect(),
        },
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
        library_replays: replays.iter().map(library_replay_json).collect(),
        indexnow: r::IndexNow {
            enabled: indexnow,
            queued,
            oldest_queued_seconds: oldest as i64,
        },
    })
    .into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    Ok(resp)
}

fn verify_queue_json(
    classes: &[registry::VerifyClass],
    interactive: &registry::InteractiveReady,
) -> r::VerifyQueue {
    let sum = |f: fn(&registry::VerifyClass) -> i64| classes.iter().map(f).sum();
    r::VerifyQueue {
        ready: sum(|c| c.ready),
        held: sum(|c| c.held),
        delayed: sum(|c| c.delayed),
        classes: classes
            .iter()
            .map(|c| r::VerifyClass {
                cost_class: c.cost_class.clone(),
                ready: c.ready,
                held: c.held,
                delayed: c.delayed,
                oldest_ready_since: c.oldest_ready_since.as_ref().map(util::rfc3339),
            })
            .collect(),
        interactive: r::InteractiveReady {
            ready: interactive.ready,
            oldest_ready_since: interactive.oldest_ready_since.as_ref().map(util::rfc3339),
        },
    }
}

fn run_counts_json(c: &registry::RunCounts) -> r::RunCounts {
    r::RunCounts {
        ended: c.ended,
        public_pass: c.public_pass,
        public_fail: c.public_fail,
        fault: c.fault,
        abandoned: c.abandoned,
    }
}

fn replay_roots(roots: &[(String, i64)]) -> Vec<r::LibraryReplayStateCount> {
    roots
        .iter()
        .map(|(state, count)| r::LibraryReplayStateCount {
            state: state.clone(),
            count: *count,
        })
        .collect()
}

fn replay_evidence(e: &qed_core::library_replay::RootEvidence) -> r::LibraryReplayEvidence {
    r::LibraryReplayEvidence {
        attempt: e.attempt,
        mode: e.mode.clone(),
        modules: e.modules,
        targets: e.targets,
        memory_bytes: e.memory_bytes,
        refused_memory_bytes: e.refused_memory_bytes,
        refused_steps: e.refused_steps.clone(),
        steps: e
            .steps
            .iter()
            .map(|s| r::LibraryReplayStep {
                name: s.name.clone(),
                verdict: s.verdict.clone(),
                exit_code: s.exit_code,
                signal: s.signal,
                wall_ms: s.wall_ms,
                peak_memory_bytes: s.peak_memory_bytes,
                module_replay_mode: s.module_replay_mode.clone(),
                resource: s.resource.map(|r| r.as_str().to_string()),
                runs: s
                    .runs
                    .iter()
                    .map(|r| r::LibraryReplayStepRun {
                        memory_limit_bytes: r.memory_limit_bytes,
                        exit_code: r.exit_code,
                        signal: r.signal,
                        out_of_memory: r.out_of_memory,
                        timed_out: r.timed_out,
                        container_wall_ms: r.container_wall_ms,
                    })
                    .collect(),
            })
            .collect(),
    }
}

fn library_replay_json(i: &library_replay::ImageReplay) -> r::LibraryReplay {
    let c = &i.current;
    let basis = qed_core::library_basis::basis_of_digest(&i.environment, &i.image_sha256);
    let note = match basis {
        qed_core::library_basis::Basis::Given => format!(
            "QED takes this image of {} as given. {} Its runs count their kernels without a replay. QED no longer replays library images (docs/decisions/0058-library-images-taken-as-given.md); this is the record of the replay that ran before, and a run that names its sealed set says so.",
            i.environment,
            qed_core::library_basis::GUARANTEE
        ),
        qed_core::library_basis::Basis::Replayed => format!(
            "QED does not take this image of {} as given. QED no longer replays library images (docs/decisions/0058-library-images-taken-as-given.md), so only a run recorded with a sealed set of this replay counts its kernels; this is the record of the replay that ran before.",
            i.environment
        ),
    };
    r::LibraryReplay {
        environment: i.environment.clone(),
        image_sha256: i.image_sha256.clone(),
        basis: basis.as_str(),
        note,
        current: r::LibraryReplayCurrent {
            kernels_sha256: c.counts.kernels_sha256.clone(),
            roots: replay_roots(&c.counts.roots),
            sealed: c.set_sha256.is_some(),
            set_sha256: c.set_sha256.clone(),
            updated_at: util::rfc3339(&c.counts.updated_at),
            not_passed: c
                .not_passed
                .iter()
                .map(|n| r::LibraryReplayRoot {
                    root: n.root.clone(),
                    state: n.state.clone(),
                    attempts: n.attempts,
                    interruptions: n.interruptions,
                    reason: n.reason.clone(),
                    started_at: util::rfc3339(&n.started_at),
                    finished_at: n.finished_at.as_ref().map(util::rfc3339),
                    updated_at: util::rfc3339(&n.updated_at),
                    modules: n.modules,
                    room_waits: n.room_waits,
                    run_after: util::rfc3339(&n.run_after),
                    split: n.split,
                    stuck: n.stuck.clone(),
                    evidence: n.evidence.as_ref().map(replay_evidence),
                })
                .collect(),
            plan: c.plan.as_ref().map(|p| r::LibraryReplayPlan {
                state: p.state.clone(),
                mode: p.mode.clone(),
                modules_per_root: p.modules_per_root,
                runs: p.runs,
                memory_bytes: p.memory_bytes.clone(),
                modules: p.modules,
                roots: p.roots,
                split: p.split,
                left: p.left,
                stuck: p
                    .stuck
                    .iter()
                    .map(|s| r::LibraryReplayStuckRoot {
                        root: s.root.clone(),
                        why: s.why.clone(),
                    })
                    .collect(),
                stuck_count: p.stuck_count,
                started_at: p.started_at.as_ref().map(util::rfc3339),
                progress_at: p.progress_at.as_ref().map(util::rfc3339),
                updated_at: util::rfc3339(&p.updated_at),
            }),
            held_jobs: c.held_jobs,
        },
        older: i
            .older
            .iter()
            .map(|k| r::LibraryReplayKey {
                kernels_sha256: k.kernels_sha256.clone(),
                roots: replay_roots(&k.roots),
                updated_at: util::rfc3339(&k.updated_at),
            })
            .collect(),
    }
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
    #[schemars(length(max = MAX_STATEMENT_BYTES))]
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
    if statement.is_some_and(|s| s.len() > MAX_STATEMENT_BYTES) {
        return Err(ApiError::bad_request(
            format!("The statement is longer than {MAX_STATEMENT_BYTES} bytes."),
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

/// Where an answer to "has this been proved already?" is read: over REST and MCP, where it names
/// the response's lists, or on the search page, which shows them below it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    Api,
    Site,
}

/// What "has this been proved already?" answers. Only a hash match is exact. Anything found from
/// the text is a candidate and is named as one: the text leaves out types Lean infers.
pub fn answer_text(m: &search::StatementMatches, text_given: bool, surface: Surface) -> String {
    if let Some(p) = &m.problem {
        return format!("This does not read as a Lean statement: {p} QED compared nothing.");
    }
    let site = surface == Surface::Site;
    let similar = !m.by_shape.is_empty() || !m.similar.is_empty();
    let negations = !m.negations.is_empty();
    let mut out: Vec<&str> = Vec::new();
    if !m.by_statement.is_empty() {
        out.push("Yes. QED has verified a theorem with exactly this statement: the same type about the same definitions.");
    } else if !m.by_hash.is_empty() {
        out.push("Yes. QED has verified a theorem with exactly this type.");
    } else if similar || negations {
        out.push("No exact match.");
    } else if text_given {
        return "No match. QED compared the statement as text, so this does not mean it is unproved.".into();
    } else {
        return "No match. QED lists no verified theorem with this hash.".into();
    }
    if similar {
        out.push(if site {
            "QED found verified theorems with a similar statement. They are listed below."
        } else {
            "QED found verified theorems with a similar statement: see similar."
        });
    }
    if negations {
        out.push(if site {
            "QED found verified theorems whose statement reads as the negation of yours, or yours as the negation of theirs. They are listed below."
        } else {
            "QED found verified theorems whose statement reads as the negation of yours, or yours as the negation of theirs: see negations."
        });
    }
    if similar || negations {
        out.push(if site {
            "QED compared the text, not the types, so each one may state something else. Read its Lean statement, and check it in Lean before you rely on it."
        } else {
            "QED compared the text, not the types, so each may state something else. Read each statement and check it in Lean before you rely on it."
        });
        let conditional = m
            .by_shape
            .iter()
            .chain(m.similar.iter().map(|(r, _)| r))
            .chain(&m.negations)
            .any(|r| r.status == "conditional");
        if conditional {
            out.push(if site {
                "A theorem marked conditional rests on an axiom beyond the standard three, and its page names it."
            } else {
                "One with status conditional rests on an axiom beyond the standard three, named in nonstandard_axioms."
            });
        }
    }
    out.join(" ")
}

fn statement_answer(
    st: &AppState,
    m: &search::StatementMatches,
    text_given: bool,
) -> r::StatementMatches {
    let matched = |x, how, score| r::MatchedItem {
        item: item(st, x),
        how,
        score,
    };
    r::StatementMatches {
        answer: answer_text(m, text_given, Surface::Api),
        parsed: m.problem.is_none(),
        exact: m
            .by_statement
            .iter()
            .map(|x| matched(x, "statement_sha256", None))
            .chain(m.by_hash.iter().map(|x| matched(x, "type_sha256", None)))
            .collect(),
        similar: m
            .by_shape
            .iter()
            .map(|x| matched(x, "same_shape", None))
            .chain(m.similar.iter().map(|(x, score)| {
                matched(
                    x,
                    "similar_statement",
                    Some((score * 100.0).round() / 100.0),
                )
            }))
            .collect(),
        negations: m
            .negations
            .iter()
            .map(|x| matched(x, "negated_shape", None))
            .collect(),
        note: "exact holds only hash matches: the same statement_sha256 (the type and every definition it uses) or the same type_sha256 (the exported type). similar and negations hold candidates QED found from the text, which it does not elaborate. same_shape: the same text once the theorem name, the names of bound variables and notation such as Nat for ℕ are set aside, binder types included. similar_statement: text similarity, with score from 0 to 1; a statement that differs only where one side leaves a binder type out is among them. negated_shape: the statement reads as the negation of yours (¬ before your statement's shape), or yours as the negation of it. A candidate can state something else, for example about another type or with a numeral of another type: read its statement and check it in Lean before you rely on it. Only theorems QED verified are searched.",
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

// ---------------------------------------------------------------------------------------------
// Profiles and the feed.

impl From<crate::pages::PageError> for ApiError {
    fn from(e: crate::pages::PageError) -> Self {
        use crate::pages::PageError;
        match e {
            PageError::NotFound { what, hint, .. } => ApiError::not_found(what, hint),
            PageError::Ambiguous { what, hint, .. } => {
                ApiError::new(StatusCode::MULTIPLE_CHOICES, "ambiguous", what, hint)
            }
            PageError::BadRequest(m) => {
                ApiError::bad_request(m, "Check the request and send it again.")
            }
            PageError::Db(e) => e.into(),
        }
    }
}

fn set(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_string())
}

/// The profile of `handle` as the API returns it: an account's or a GitHub owner's.
pub async fn profile_json(st: &Shared, handle: &str) -> Result<r::Profile, ApiError> {
    use crate::pages::profile::resolve;
    let missing = || {
        ApiError::not_found(
            format!("QED has no profile called {handle}."),
            "A profile exists for each QED account and for each GitHub owner with a verified result. Search with search_theorems or GET /api/v1/theorems?q= to find the owner.",
        )
    };
    let handle = handle.trim_start_matches('@').to_ascii_lowercase();
    let resolved = |r: Result<_, crate::pages::PageError>| match r {
        Err(crate::pages::PageError::NotFound { .. }) => Err(missing()),
        other => other.map_err(ApiError::from),
    };
    let who = match resolved(resolve(st, &handle, false).await)? {
        Ok(who) => who,
        // The page has another address: the login in the case GitHub writes it, or the account's
        // handle. Resolve that one; it cannot redirect again.
        Err(login) => match resolved(resolve(st, &login.to_ascii_lowercase(), false).await)? {
            Ok(who) => who,
            Err(_) => return Err(missing()),
        },
    };
    let owner = who.avatar_owner();
    let avatar_url = crate::avatar::url(st, &owner)
        .await
        .map(|path| st.cfg.url(&path));
    let followers = qed_core::db::follows::followers_of(&st.db, who.identity, &who.login).await?;
    let following = match &who.account {
        Some(a) => Some(qed_core::db::follows::following_count(&st.db, a.id).await?),
        None => None,
    };
    let pinned = match &who.account {
        Some(a) => {
            let ids = qed_core::db::profiles::eligible_pins(&st.db, a.id).await?;
            qed_core::read::owners::results(&st.db, &ids)
                .await?
                .iter()
                .map(|(row, _)| item(st, row))
                .collect()
        }
        None => Vec::new(),
    };
    let f = &who.fields;
    let github = match &who.account {
        Some(a) => a.github.clone(),
        None => Some(who.login.clone()),
    };
    Ok(r::Profile {
        handle: who.login.to_ascii_lowercase(),
        kind: if who.account.is_some() {
            "account"
        } else {
            "github_owner"
        },
        display_name: who.name(),
        biography: set(&f.biography),
        affiliation: set(&f.affiliation),
        location: set(&f.location),
        website: f.website.clone(),
        orcid: f.orcid.clone(),
        github,
        canonical_url: st.cfg.url(&who.page),
        avatar_url,
        claimed: !matches!(who.standing, crate::pages::profile::Standing::Unclaimed),
        claimed_by: match &who.standing {
            crate::pages::profile::Standing::ClaimedBy(h) => Some(h.clone()),
            _ => None,
        },
        joined: who.account.as_ref().map(|a| util::rfc3339(&a.created_at)),
        followers,
        following,
        verified: who.summary.verified,
        conditional: who.summary.conditional,
        uses: who.summary.uses,
        last_checked: who.summary.last_checked.as_ref().map(util::rfc3339),
        pinned,
    })
}

/// `GET /api/v1/accounts/{handle}`.
pub async fn get_account(State(st): State<Shared>, Path(handle): Path<String>) -> ApiResult {
    ok(profile_json(&st, &handle).await?)
}

/// `PUT /api/v1/account/profile`: replace the five text fields of the account the token belongs
/// to. The pinned results stay as they are.
pub async fn put_profile(
    State(st): State<Shared>,
    Peer(peer): Peer,
    headers: HeaderMap,
    body: Result<
        Json<qed_core::db::profiles::ProfileInput>,
        axum::extract::rejection::JsonRejection,
    >,
) -> ApiResult {
    use qed_core::db::profiles::{self, FieldError};
    let ip = client_ip(&headers, peer, st.cfg.trust_proxy);
    let account = crate::native::authenticate(&st, Some(&headers), &ip).await?;
    let Json(input) = body.map_err(crate::native::body_error)?;
    let fail = |e: FieldError| {
        let field = e.field();
        let status = if e == FieldError::Store {
            StatusCode::SERVICE_UNAVAILABLE
        } else {
            StatusCode::UNPROCESSABLE_ENTITY
        };
        let message = e.to_string();
        let next = "Correct the field and send the whole body again; nothing was saved.";
        let mut err = if status == StatusCode::SERVICE_UNAVAILABLE {
            ApiError::unavailable(&message, "Send the request again in a moment.")
        } else {
            ApiError::new(status, "invalid", &message, next)
        };
        if !field.is_empty() {
            err.fields.push(r::FieldError {
                field: field.to_string(),
                code: "invalid".into(),
                message,
                next: next.into(),
            });
        }
        err
    };
    let fields = profiles::validate(&input).map_err(fail)?;
    profiles::save(&st.db, account.id, &fields)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "saving a profile failed");
            fail(FieldError::Store)
        })?;
    let mut resp = Json(profile_json(&st, &account.name).await?).into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(resp)
}

/// The tabs of the feed.
pub const FEED_TABS: [&str; 3] = ["following", "all", "you"];

/// Events in one page of the feed.
const FEED_PAGE: i64 = 20;

fn feed_event(st: &AppState, e: &read::feed::Event) -> r::FeedEvent {
    use read::feed::Event;
    let base = |kind, summary: String| r::FeedEvent {
        kind,
        at: util::rfc3339(&e.at()),
        summary,
        owner: None,
        project: None,
        repo_url: None,
        run_day: None,
        count: None,
        more_than: None,
        first: Vec::new(),
        verification: None,
        passed: None,
        toolchain: None,
        by: None,
        by_url: None,
    };
    let named = |owner: &str, project: &str, repo_url: &Option<String>| {
        crate::pages::profile::overview::project_name(owner, project, repo_url.as_deref(), true)
    };
    match e {
        Event::Verified {
            owner,
            project,
            repo_url,
            run_day,
            count,
            more_than,
            first,
            ..
        } => {
            let n = if *more_than {
                format!("More than {} new results", util::n(*count))
            } else {
                util::plural(*count, "new result", "new results")
            };
            r::FeedEvent {
                owner: set(owner),
                project: Some(project.clone()),
                repo_url: repo_url.clone(),
                run_day: Some(run_day.to_string()),
                count: Some(*count),
                more_than: Some(*more_than),
                first: first.iter().map(|t| item(st, t)).collect(),
                ..base(
                    "verified",
                    format!(
                        "{n} verified in {} on {run_day}.",
                        named(owner, project, repo_url)
                    ),
                )
            }
        }
        Event::CheckedAgain {
            owner,
            project,
            repo_url,
            run_id,
            passed,
            toolchain,
            ..
        } => r::FeedEvent {
            owner: set(owner),
            project: Some(project.clone()),
            repo_url: repo_url.clone(),
            verification: Some(verification_ref(st, *run_id)),
            passed: Some(*passed),
            toolchain: toolchain.clone(),
            ..base(
                "checked_again",
                format!(
                    "QED checked {} again{}. {}",
                    named(owner, project, repo_url),
                    toolchain
                        .as_deref()
                        .map(|t| format!(" with {}", util::lean_version(t)))
                        .unwrap_or_default(),
                    if *passed {
                        "It passed."
                    } else {
                        "It did not pass."
                    }
                ),
            )
        },
        Event::Followed { by, .. } => r::FeedEvent {
            by: Some(by.clone()),
            by_url: Some(st.cfg.url(&qed_core::read::owners::page(by))),
            ..base("followed", format!("{by} followed you."))
        },
    }
}

/// One page of the feed in `tab`. `following` and `you` are about an account, so they need its
/// token; `all` needs none.
pub async fn feed_json(
    st: &Shared,
    tab: Option<&str>,
    after: Option<&str>,
    headers: Option<&HeaderMap>,
    ip: &str,
    limit: qed_core::db::account_limits::Limit,
) -> Result<r::Feed, ApiError> {
    use read::feed::{Cursor, Scope};
    let tab: &'static str = match tab.filter(|t| !t.is_empty()).unwrap_or("all") {
        "following" => "following",
        "all" => "all",
        "you" => "you",
        other => {
            return Err(ApiError::bad_request(
                format!("tab {other:?} is not a feed tab."),
                format!("Use tab={}. The default is all.", FEED_TABS.join(", tab=")),
            )
            .suggest(
                FEED_TABS
                    .iter()
                    .filter(|t| other.is_empty() || t.contains(other) || other.contains(*t))
                    .map(|t| Value::String((*t).into()))
                    .collect(),
            ));
        }
    };
    let cursor = match after {
        None | Some("") => None,
        Some(a) => Some(Cursor::parse(a).ok_or_else(|| {
            ApiError::bad_request(
                "after is not a cursor this feed gave out.",
                "Pass the next_cursor of the previous page unchanged, or leave after out for the first page.",
            )
        })?),
    };
    let scope = match tab {
        "all" => Scope::All,
        _ => {
            let account = crate::native::authenticate_for(st, headers, ip, limit)
                .await
                .map_err(|mut e| {
                    if e.code == "authentication_required" {
                        e.message = format!(
                            "The {tab} tab is about your account, so it needs a QED access token."
                        );
                        e.next = "Send the token in the Authorization header as Bearer, or use tab=all, which needs none.".into();
                    }
                    e
                })?;
            if tab == "following" {
                Scope::Following(account.id)
            } else {
                Scope::You(account.id)
            }
        }
    };
    let (events, next) = read::feed::events(&st.db, scope, cursor.as_ref(), FEED_PAGE).await?;
    Ok(r::Feed {
        tab,
        events: events.iter().map(|e| feed_event(st, e)).collect(),
        next_cursor: next.map(|c| c.to_string()),
    })
}

/// `GET /api/v1/feed?tab=following|all|you&after=`.
pub async fn get_feed(
    State(st): State<Shared>,
    Peer(peer): Peer,
    headers: HeaderMap,
    ApiQuery(q): ApiQuery<FeedQuery>,
) -> ApiResult {
    let ip = client_ip(&headers, peer, st.cfg.trust_proxy);
    let feed = feed_json(
        &st,
        q.tab.as_deref(),
        q.after.as_deref(),
        Some(&headers),
        &ip,
        qed_core::db::account_limits::Limit::ApiRequestsPerMinute,
    )
    .await?;
    let mut resp = Json(&feed).into_response();
    let cache = if feed.tab == "all" {
        "public, max-age=30"
    } else {
        "private, no-store"
    };
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    Ok(resp)
}

/// Query of `GET /api/v1/feed`.
#[derive(Deserialize, JsonSchema)]
pub struct FeedQuery {
    /// `following`, `all` or `you`. Default `all`. `following` and `you` need an access token.
    #[schemars(extend("enum" = ["following", "all", "you"]))]
    pub tab: Option<String>,
    /// `next_cursor` of the previous page.
    pub after: Option<String>,
}

#[cfg(test)]
mod status_tests {
    use qed_core::read::registry::WORKER_STARTS_SHOWN;

    /// The status's worker starts name the limit of their list that the read applies.
    #[test]
    fn the_worker_starts_name_the_limit_of_their_list() {
        let doc = crate::openapi::document("https://qedsquare.com");
        let said =
            doc["components"]["schemas"]["WorkerStarts"]["properties"]["first_seen"]["description"]
                .as_str()
                .unwrap_or_default()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
        assert!(
            said.contains(&format!("at most {WORKER_STARTS_SHOWN}.")),
            "{said:?}"
        );
    }
}

#[cfg(test)]
mod tests {
    /// Every query parameter the OpenAPI document names for an `/api/v1` operation is one
    /// [`super::known_params`] lets through, so a documented parameter is never refused.
    #[test]
    fn every_documented_query_parameter_is_accepted() {
        let doc = crate::openapi::document("https://qedsquare.com");
        let mut missing = Vec::new();
        for (path, operations) in doc["paths"].as_object().into_iter().flatten() {
            let Some(route) = path.strip_prefix("/api/v1") else {
                continue;
            };
            let allowed: &[&str] = super::PARAMS
                .iter()
                .find(|(p, _)| *p == route)
                .map(|(_, a)| *a)
                .unwrap_or(&[]);
            for operation in operations.as_object().into_iter().flatten().map(|(_, o)| o) {
                for parameter in operation["parameters"].as_array().into_iter().flatten() {
                    let name = parameter["name"].as_str().unwrap_or_default();
                    if parameter["in"] == "query" && !allowed.contains(&name) {
                        missing.push(format!("{path} ?{name}"));
                    }
                }
            }
        }
        assert!(missing.is_empty(), "refused but documented: {missing:?}");
    }
}
