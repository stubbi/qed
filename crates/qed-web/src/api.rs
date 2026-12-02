//! The REST API, `/api/v1`. JSON in and out; every error is
//! `{"error": {"code", "message", "next"}}` with a status that matches the code.

use axum::Json;
use axum::extract::{Path, Query, Request, State};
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
            headers: vec![],
        }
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
        ApiError {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            code: "invalid",
            message,
            next,
            fields,
            headers: vec![],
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
        e.headers = d.headers();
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
        a.headers.push(("retry-after", "60".into()));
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
        let mut resp = (self.status, Json(body)).into_response();
        for (k, v) in self.headers {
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

/// The key inside a cursor of `kind`: `s` for ranked search results, `r` for newest-first lists.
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
    pub next_cursor: Option<String>,
}

/// Ranked matches for `q`, or with no `q` the newest verified theorems, filtered. Both page by
/// keyset cursor.
pub async fn theorem_page(
    st: &AppState,
    q: &str,
    filters: &search::Filters,
    field: Option<&str>,
    limit: i64,
    cursor: Option<&str>,
) -> Result<TheoremPage, ApiError> {
    if !q.trim().is_empty() {
        let after = match cursor_decode(cursor, 's')? {
            Some(k) => Some(search::SearchKey::decode(&k).ok_or_else(|| {
                ApiError::bad_request(
                    "The cursor is not one QED gave out.",
                    "Pass back next_cursor exactly, or leave cursor out to start again.",
                )
            })?),
            None => None,
        };
        let r = search::search(&st.db, q, filters, after, limit).await?;
        return Ok(TheoremPage {
            total: Some(r.total),
            capped: r.capped,
            partial: r.partial,
            next_cursor: r.next.map(|k| cursor_encode('s', &k.encode())),
            rows: r.rows,
        });
    }
    let after = match cursor_decode(cursor, 'r')? {
        Some(k) => Some(theorems::RecentKey::decode(&k).ok_or_else(|| {
            ApiError::bad_request(
                "The cursor is not one QED gave out.",
                "Pass back next_cursor exactly, or leave cursor out to start again.",
            )
        })?),
        None => None,
    };
    let project = match &filters.project {
        Some(slug) => Some(registry::project(&st.db, slug).await?.ok_or_else(|| {
            ApiError::not_found(
                format!("QED has no project {slug}."),
                "GET /api/v1/projects lists every project with verified theorems.",
            )
        })?),
        None => None,
    };
    let rows = theorems::recent_page(
        &st.db,
        project.as_ref().map(|p| p.id),
        filters.field.as_deref(),
        filters.status.as_deref(),
        after,
        limit + 1,
    )
    .await?;
    let more = rows.len() as i64 > limit;
    let rows: Vec<_> = rows.into_iter().take(limit as usize).collect();
    let total = match (&project, field, &filters.status) {
        (Some(p), None, None) => Some(p.theorems),
        (None, Some(f), None) => Some(stats::field(&st.db, f).await?),
        (None, None, None) => st.counts().await.ok().map(|c| c.verified + c.conditional),
        _ => None,
    };
    Ok(TheoremPage {
        next_cursor: if more {
            rows.last()
                .and_then(theorems::RecentKey::of)
                .map(|k| cursor_encode('r', &k.encode()))
        } else {
            None
        },
        rows,
        total,
        capped: false,
        partial: false,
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
#[derive(Serialize)]
pub struct TheoremItem {
    pub name: String,
    pub project: String,
    pub slug: String,
    pub url: String,
    pub api_url: String,
    pub status: String,
    pub statement: Option<String>,
    pub module: Option<String>,
    pub verified_at: Option<String>,
    pub kernels_accepted: usize,
    pub kernels: usize,
    /// Axioms beyond propext, Classical.choice and Quot.sound; empty for a verified theorem.
    pub nonstandard_axioms: Vec<String>,
    /// The run behind the status: its record and its sealed attestation.
    pub verification: Option<String>,
    pub verification_api_url: Option<String>,
}

pub fn item(st: &AppState, r: &theorems::TheoremRow) -> TheoremItem {
    let ks = kernels::from_json(r.kernels.as_ref().unwrap_or(&Value::Null));
    let (acc, _, _) = kernels::summary(&ks);
    let path = util::slug_path(&r.slug);
    TheoremItem {
        name: r.name.clone(),
        project: r.project_slug.clone(),
        slug: r.slug.clone(),
        url: st.cfg.url(&path),
        api_url: st.cfg.url(&format!(
            "/api/v1/theorems{}",
            path.trim_start_matches("/t")
        )),
        status: r.status.clone(),
        statement: r.type_text.clone(),
        module: r.module.clone(),
        verified_at: r.last_verified_at.as_ref().map(util::rfc3339),
        kernels_accepted: acc,
        kernels: ks.len(),
        nonstandard_axioms: r
            .axioms
            .iter()
            .flatten()
            .filter(|a| !read::is_standard_axiom(a))
            .cloned()
            .collect(),
        verification: r.verification_id.map(|v| v.to_string()),
        verification_api_url: r
            .verification_id
            .map(|v| st.cfg.url(&format!("/api/v1/verifications/{v}"))),
    }
}

#[derive(Deserialize, Default)]
pub struct ListQuery {
    pub q: Option<String>,
    pub project: Option<String>,
    pub field: Option<String>,
    pub status: Option<String>,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

/// `GET /api/v1/theorems`
pub async fn list_theorems(State(st): State<Shared>, Query(q): Query<ListQuery>) -> ApiResult {
    let limit = limit_of(q.limit, 20)?;
    if let Some(s) = q.status.as_deref().filter(|s| !s.is_empty())
        && !read::LISTED.contains(&s)
    {
        return Err(ApiError::bad_request(
            format!("status {s} is not listed."),
            "Use verified or conditional. Theorems that are pending or failed are not listed; a submission's status is at GET /api/v1/submissions/{id}.",
        ));
    }
    if let Some(f) = q.field.as_deref().filter(|f| !f.is_empty())
        && fields::field(f).is_none()
    {
        return Err(ApiError::bad_request(
            format!("There is no field {f}."),
            "GET /api/v1/fields lists the field ids.",
        ));
    }
    let filters = search::Filters {
        project: q.project.clone().filter(|p| !p.is_empty()),
        field: q
            .field
            .clone()
            .filter(|f| !f.is_empty())
            .map(|f| fields::matching_ids(&f)),
        status: q.status.clone().filter(|s| !s.is_empty()),
    };
    let text = q.q.clone().unwrap_or_default();
    let field = q.field.as_deref().filter(|f| !f.is_empty());
    let page = theorem_page(&st, &text, &filters, field, limit, q.cursor.as_deref()).await?;
    ok(json!({
        "items": page.rows.iter().map(|x| item(&st, x)).collect::<Vec<_>>(),
        "total": page.total,
        "total_is_lower_bound": page.capped,
        "matched": (!text.trim().is_empty()).then_some(if page.partial { "some words" } else { "every word" }),
        "order": if text.trim().is_empty() { "newest" } else { "relevance" },
        "next_cursor": page.next_cursor,
    }))
}

/// The full JSON of a theorem, shared with MCP.
pub async fn theorem_json(st: &AppState, project: &str, name: &str) -> Result<Value, ApiError> {
    let Some(t) = theorems::detail(&st.db, &format!("{project}/{name}")).await? else {
        return Err(ApiError::not_found(
            format!("QED has no theorem {name} in {project}."),
            format!(
                "Search with GET /api/v1/theorems?q={}. Only verified theorems have records.",
                util::q(name)
            ),
        ));
    };
    let path = util::theorem_path(&t.project_slug, &t.name);
    let listed = read::LISTED.contains(&t.status.as_str());
    let ks = kernels::from_json(t.kernels.as_ref().unwrap_or(&Value::Null));
    let uses = t.uses.clone().unwrap_or_default();
    let deps = theorems::by_names(&st.db, &uses, t.project_id).await?;
    let (dependents, dep_total) = theorems::dependents(&st.db, &t.name, 50).await?;
    let runs = theorems::runs(&st.db, t.project_id, &t.name, t.verification_id).await?;
    let axioms = t.axioms.clone().unwrap_or_default();
    let kind = t.kind.clone().unwrap_or_else(|| "theorem".into());
    Ok(json!({
        "name": t.name,
        "project": t.project_slug,
        "slug": t.slug,
        "url": st.cfg.url(&path),
        "listed": listed,
        "status": t.status,
        "note": "QED checked this Lean statement. It did not check whether the statement means what its authors or any informal text say.",
        "statement": crate::render::lean_statement(&kind, &t.name, t.type_text.as_deref().unwrap_or("")),
        "type": t.type_text,
        "type_sha256": t.type_sha256,
        "kind": kind,
        "title": t.title,
        "docstring": t.docstring,
        "docstring_is_authors": true,
        "module": t.module,
        "file": t.file.clone().or_else(|| t.module.as_deref().map(util::module_file)),
        "line": t.line,
        "source_url": match (&t.repository(), &t.commit(), &t.module) {
            (Some(r), Some(c), Some(m)) => util::source_url(r, c, &t.file.clone().unwrap_or_else(|| util::module_file(m)), t.line),
            _ => None,
        },
        "axioms": axioms,
        "nonstandard_axioms": axioms.iter().filter(|a| !read::is_standard_axiom(a)).collect::<Vec<_>>(),
        "kernels": ks.iter().map(|k| json!({"name": k.name, "verdict": k.verdict, "recorded": k.recorded, "version": k.version, "seconds": k.seconds})).collect::<Vec<_>>(),
        "verified_at": t.last_verified_at.as_ref().map(util::rfc3339),
        "first_verified_at": t.first_verified_at.as_ref().map(util::rfc3339),
        "verification": t.verification_id.map(|v| json!({
            "id": v, "url": st.cfg.url(&format!("/v/{v}")), "api_url": st.cfg.url(&format!("/api/v1/verifications/{v}")),
            "result": t.verification_result, "finished_at": t.finished_at.as_ref().map(util::rfc3339),
            "attestation_sha256": t.attestation_sha256, "log_seq": t.log_seq, "fixture": t.fixture.unwrap_or(false)
        })),
        "environment": {"id": t.environment_id, "toolchain": t.toolchain, "packages": t.packages, "image_digest": t.image_digest, "verifier": t.verifier_version},
        "commit": t.commit(),
        "credit": t.candidate_credit.as_ref().map(|c| json!({"as_recorded_by_repository": c, "note": "The repository's own record. QED did not check it."})),
        "project_info": {"name": t.project_name, "repository": t.repository(), "homepage": t.project_homepage, "licence": t.project_licence, "url": st.cfg.url(&format!("/p/{}", util::seg(&t.project_slug)))},
        "source": {"id": t.source_id, "name": t.source_name, "url": t.source_url, "licence": t.source_licence},
        "uses_listed": deps.iter().filter(|d| d.name != t.name).map(|d| json!({"name": d.name, "url": st.cfg.url(&util::slug_path(&d.slug))})).collect::<Vec<_>>(),
        "uses": uses,
        "used_by": {"total": dep_total, "items": dependents.iter().map(|d| json!({"name": d.name, "url": st.cfg.url(&util::slug_path(&d.slug))})).collect::<Vec<_>>()},
        "runs": runs.iter().map(|r| json!({
            "id": r.verification_id, "result": r.result, "finished_at": util::rfc3339(&r.finished_at),
            "toolchain": r.toolchain, "environment": r.environment_id, "log_seq": r.log_seq, "fixture": r.fixture,
            "kernels": kernels::from_json(&r.kernels).iter().map(|k| json!({"name": k.name, "verdict": k.verdict})).collect::<Vec<_>>()
        })).collect::<Vec<_>>(),
        "badge": st.cfg.url(&format!("/badge/{}/{}.svg", util::seg(&t.project_slug), util::seg(&t.name))),
    }))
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
    })?;
    let Some(v) = verifications::get(&st.db, uuid).await? else {
        return Err(ApiError::not_found(
            format!("QED has no verification {id}."),
            "GET /api/v1/log/entries lists every sealed verification.",
        ));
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

/// `GET /api/v1/verifications/{id}/steps/{n}/log`
pub async fn get_step_log(
    State(st): State<Shared>,
    Path((id, n)): Path<(String, usize)>,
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
    let steps = runs::steps(&st.db, v.id, &v.attestation).await?;
    let Some(s) = steps.iter().find(|s| s.index == n) else {
        return Err(ApiError::not_found(
            format!("Verification {id} has no step {n}."),
            format!("Steps are numbered 1 to {}.", steps.len()),
        ));
    };
    let Some(log) = runs::step_log(&st.db, v.id, s, &v.attestation).await? else {
        return Err(ApiError::not_found(
            format!("Step {n} kept no log."),
            "The step list in GET /api/v1/verifications/{id} says which steps have logs.",
        ));
    };
    let mut r = (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        crate::render::strip_ansi(&log.text),
    )
        .into_response();
    r.headers_mut().insert(
        "x-qed-log-truncated",
        HeaderValue::from_static(if log.truncated { "true" } else { "false" }),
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
pub async fn log_entries(State(st): State<Shared>, Query(q): Query<EntriesQuery>) -> ApiResult {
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
    pub contact: Option<String>,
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
                b.repository.as_deref().unwrap_or(""),
                b.commit.as_deref().unwrap_or(""),
                b.contact.as_deref(),
                via,
                &hash,
            )
            .await?
        }
        Some("pair") => {
            submit::pair(
                &st.db,
                b.challenge.as_deref().unwrap_or(""),
                b.solution.as_deref().unwrap_or(""),
                b.contact.as_deref(),
                via,
                &hash,
            )
            .await?
        }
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
            "next": "QED verifies submissions in queue order. Poll the api_url, or open status_url, to see the run when it starts.",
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
pub async fn get_submission(State(st): State<Shared>, Path(id): Path<String>) -> ApiResult {
    let uuid = Uuid::parse_str(&id).map_err(|_| {
        ApiError::bad_request(
            format!("{id} is not a submission id."),
            "Use the submission_id QED returned.",
        )
    })?;
    let Some(s) = submissions::get(&st.db, uuid).await? else {
        return Err(ApiError::not_found(
            format!("QED has no submission {id}."),
            "Use the submission_id QED returned when you submitted.",
        ));
    };
    let runs = match s.candidate_id {
        Some(c) => submissions::runs(&st.db, c).await?,
        None => vec![],
    };
    let listed = match s.candidate_id {
        Some(c) => submissions::listed_theorems(&st.db, c).await?,
        None => vec![],
    };
    let position = submissions::queue_position(&st.db, s.candidate_id.unwrap_or_default()).await?;
    let mut r = Json(json!({
        "id": s.id, "via": s.via, "created_at": util::rfc3339(&s.created_at), "kind": s.kind, "state": s.state, "reason": s.reason,
        "queue_position": position,
        "runs": runs.iter().map(|r| json!({"id": r.id, "result": r.result, "reason": r.reason, "finished_at": util::rfc3339(&r.finished_at), "url": st.cfg.url(&format!("/v/{}", r.id))})).collect::<Vec<_>>(),
        "listed": listed.iter().map(|(slug, name, status)| json!({"name": name, "status": status, "url": st.cfg.url(&util::slug_path(slug))})).collect::<Vec<_>>(),
        "status_url": st.cfg.url(&format!("/submit/{}", s.id)),
    }))
    .into_response();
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
                a.headers.push(("retry-after", r.to_string()));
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
    let _: Value = serde_json::from_slice(&body).map_err(|e| {
        ApiError::bad_request(
            format!("The body is not JSON: {e}"),
            "Send the signed result qed-verify wrote, as JSON.",
        )
    })?;
    if !read::table_exists(&st.db, "witness_runs").await? {
        let mut e = ApiError::unavailable(
            "This server does not accept witness runs yet.",
            "The witness format and its storage are being added. See /witness for the protocol, and try again after the next release.",
        );
        e.headers.push(("retry-after", "86400".into()));
        return Err(e);
    }
    Err(ApiError::unavailable(
        "Witness runs are stored by the worker's ingest, which this server does not run yet.",
        "See /witness. The endpoint will accept runs once the engine's witness ingest is deployed.",
    ))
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
    if statement.is_none() && hash.is_none() {
        return Err(ApiError::bad_request(
            "Give a Lean statement or a type hash.",
            "Send statement (for example \"theorem t (n : ℕ) : n + 0 = n\") or type_sha256 (64 hexadecimal digits).",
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
    let m = search::find_statement(&st.db, statement, hash, limit).await?;
    let mut similar: Vec<Value> = m
        .similar
        .iter()
        .map(|r| {
            let mut v = serde_json::to_value(item(st, r)).unwrap_or_default();
            v["match"] = json!("similar text");
            v
        })
        .collect();
    if let Some(text) = statement
        && let Ok(hits) = st.pisa.search(text, 8).await
    {
        let seen: Vec<&str> = m
            .by_hash
            .iter()
            .chain(&m.by_text)
            .chain(&m.similar)
            .map(|r| r.name.as_str())
            .collect();
        let names: Vec<String> = hits
            .into_iter()
            .map(|h| h.name)
            .filter(|n| !seen.contains(&n.as_str()))
            .collect();
        for r in search::by_exact_names(&st.db, &names).await? {
            let mut v = serde_json::to_value(item(st, &r)).unwrap_or_default();
            v["match"] = json!("similar meaning (PISA search)");
            similar.push(v);
        }
    }
    let exact: Vec<Value> = m
        .by_hash
        .iter()
        .map(|r| (r, "type_sha256"))
        .chain(m.by_text.iter().map(|r| (r, "statement_text")))
        .map(|(r, how)| {
            let mut v = serde_json::to_value(item(st, r)).unwrap_or_default();
            v["match"] = json!(how);
            v
        })
        .collect();
    let answer = if !m.by_hash.is_empty() {
        "Yes. QED has verified a theorem with exactly this type."
    } else if !m.by_text.is_empty() {
        "Probably. QED has verified a theorem whose statement reads the same. Compare the type hash to be sure, since the same text can elaborate differently under other imports."
    } else {
        "QED has not verified this statement. The closest verified statements are listed."
    };
    Ok(json!({
        "answer": answer,
        "exact": exact,
        "similar": similar,
        "note": "Matches are by the exported type's SHA-256 first, then by statement text with whitespace and the name removed, then by text similarity and PISA search. Only theorems QED verified are searched.",
    }))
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
pub async fn get_find_statement(State(st): State<Shared>, Query(b): Query<FindBody>) -> ApiResult {
    ok(find_statement_json(&st, &b).await?)
}
