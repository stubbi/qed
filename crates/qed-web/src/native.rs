//! HTTP endpoints for authenticated QED-native drafts and published revisions.

use askama::Template;
use axum::Json;
use axum::extract::{ConnectInfo, FromRequestParts, Path, State, rejection::JsonRejection};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header, request::Parts};
use axum::response::{IntoResponse, Response};
use qed_core::db::native;
use qed_source::Revision;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::api::{ApiError, ApiQuery};
use crate::filters;
use crate::state::{AppState, Shared};

pub(crate) struct Owner(pub(crate) native::Account);

/// A JSON body and its bytes. A body that does not parse is still read for the toolchains it
/// pins, so a refused nightly or fork is recorded as demand (ADR 0052). The rejection is the one
/// `Json` gives, so the reply does not change.
pub(crate) struct JsonWithBytes<T> {
    pub(crate) json: Result<Json<T>, JsonRejection>,
    pub(crate) bytes: axum::body::Bytes,
}

impl<S, T> axum::extract::FromRequest<S> for JsonWithBytes<T>
where
    S: Send + Sync,
    T: serde::de::DeserializeOwned,
{
    type Rejection = std::convert::Infallible;

    async fn from_request(req: axum::extract::Request, state: &S) -> Result<Self, Self::Rejection> {
        use axum::body::{Body, Bytes};
        // The body limit and the content type are read from these again by `Json`.
        let headers = req.headers().clone();
        let extensions = req.extensions().clone();
        let bytes = match Bytes::from_request(req, state).await {
            Ok(bytes) => bytes,
            Err(e) => {
                return Ok(Self {
                    json: Err(e.into()),
                    bytes: Bytes::new(),
                });
            }
        };
        let mut again = axum::extract::Request::new(Body::from(bytes.clone()));
        *again.headers_mut() = headers;
        *again.extensions_mut() = extensions;
        Ok(Self {
            json: Json::from_request(again, state).await,
            bytes,
        })
    }
}

/// At most this many toolchains of one refused body are recorded.
const MAX_REFUSED_TOOLCHAINS: usize = 10;

/// Record the toolchains of a refused body that QED would never serve, a nightly or a fork,
/// read at `pointer` in the body or, with `items`, in each element of its `items`. Validation
/// refuses those strings before any enqueue, so this is where their demand is kept. A lost ask
/// is logged and the refusal stands.
pub(crate) async fn record_refused_toolchains(
    state: &AppState,
    body: &[u8],
    items: bool,
    pointer: &str,
    account: Uuid,
    via: &str,
) {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return;
    };
    let found: Vec<&Value> = if items {
        value["items"]
            .as_array()
            .map(|a| a.iter().filter_map(|i| i.pointer(pointer)).collect())
            .unwrap_or_default()
    } else {
        value.pointer(pointer).into_iter().collect()
    };
    let mut seen = std::collections::BTreeSet::new();
    for toolchain in found.into_iter().filter_map(Value::as_str) {
        if seen.insert(toolchain.trim()) && seen.len() <= MAX_REFUSED_TOOLCHAINS {
            record_refused_toolchain(state, toolchain, account, via).await;
        }
    }
}

/// Record `toolchain` as demand when it is one QED would never serve. `record_demand` keeps only
/// strings with a toolchain's shape. Anything else is left to the path that refuses it.
pub(crate) async fn record_refused_toolchain(
    state: &AppState,
    toolchain: &str,
    account: Uuid,
    via: &str,
) {
    use qed_core::db::toolchains::{ToolchainKind, classify, record_demand};
    let (trimmed, kind) = classify(toolchain);
    if !matches!(kind, ToolchainKind::Unsupported(_)) {
        return;
    }
    if let Err(e) = record_demand(&state.db, &trimmed, Some(account), via).await {
        tracing::warn!(error = %e, toolchain = %trimmed, "recording toolchain demand failed");
    }
}

impl FromRequestParts<Shared> for Owner {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &Shared) -> Result<Self, ApiError> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<std::net::SocketAddr>>()
            .map(|info| info.0);
        let ip = crate::net::client_ip(&parts.headers, peer, state.cfg.trust_proxy);
        authenticate(state, Some(&parts.headers), &ip)
            .await
            .map(Self)
    }
}

/// The account of an API request's QED access token ([`authenticate_for`] its API requests).
pub(crate) async fn authenticate(
    state: &AppState,
    headers: Option<&HeaderMap>,
    ip: &str,
) -> Result<native::Account, ApiError> {
    authenticate_for(
        state,
        headers,
        ip,
        qed_core::db::account_limits::Limit::ApiRequestsPerMinute,
    )
    .await
}

/// The account of a request's QED access token. Authentications are limited per address, so that
/// tokens cannot be guessed, as before limits per account: a failed one always counts, and so
/// does a successful one unless the operator raised the account's `limit` (its API requests, or
/// its MCP requests for a tool) above its plan. Past the address's limit, every authentication
/// from it is refused, a raised account's too.
pub(crate) async fn authenticate_for(
    state: &AppState,
    headers: Option<&HeaderMap>,
    ip: &str,
    limit: qed_core::db::account_limits::Limit,
) -> Result<native::Account, ApiError> {
    let token = headers.and_then(bearer).ok_or_else(unauthenticated)?;
    // Looked up for this request's limits a moment ago, found to be no one's, and counted then.
    if state.callers.refused(token) {
        return Err(unauthenticated());
    }
    if !crate::account_limits::failures_allowed(&state.limiter, ip) {
        return Err(ApiError::limited(
            &crate::account_limits::failures_decision(&state.limiter, ip),
            "authentication requests a minute",
        ));
    }
    let found = native::authenticate(&state.db, token)
        .await
        .map_err(api_error)?;
    let Some(account) = found else {
        crate::account_limits::count_failure(&state.limiter, ip);
        return Err(unauthenticated());
    };
    if crate::account_limits::counts_per_address(state, account.id, limit).await {
        crate::account_limits::count_failure(&state.limiter, ip);
    }
    Ok(account)
}

/// The token of an `Authorization: Bearer` header.
pub(crate) fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
        .map(|(_, token)| token)
}

pub(crate) fn unauthenticated() -> ApiError {
    let mut error = ApiError::new(
        StatusCode::UNAUTHORIZED,
        "authentication_required",
        "A current QED access token is required.",
        "Send the token in the Authorization header using Bearer authentication.",
    );
    error.header("www-authenticate", "Bearer realm=\"QED\"".into());
    error
}

/// `api_error` for a handler that knows the site's origin, so an unsupported toolchain links
/// to the absolute `/toolchains` page.
pub(crate) fn api_error_at(origin: &str, error: native::Error) -> ApiError {
    match error {
        native::Error::UnsupportedToolchain(toolchain) => {
            let (message, next) = unsupported_toolchain_copy(&toolchain, origin);
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsupported_toolchain",
                message,
                next,
            )
        }
        other => api_error(other),
    }
}

/// What to tell someone who pinned a Lean release QED does not check. The request is recorded
/// either way, but it counts only from an account old enough, so the reply states the rule rather
/// than promising a count. A nightly or a fork is never wanted, so it is told only where to look.
pub(crate) fn unsupported_toolchain_copy(toolchain: &str, origin: &str) -> (String, String) {
    use qed_core::db::toolchains::{ToolchainKind, classify};
    use qed_core::read::toolchains::{MIN_ACCOUNT_AGE_DAYS, WANTED_AT_ACCOUNTS, WINDOW_DAYS};
    let (toolchain, kind) = classify(toolchain);
    let see = format!("See {origin}/toolchains for the releases QED checks.");
    match kind {
        ToolchainKind::Unsupported(reason) => {
            (format!("QED does not check {toolchain}: {reason}."), see)
        }
        _ => (
            format!(
                "QED does not check {} yet. QED recorded your request.",
                crate::util::lean_version(&toolchain)
            ),
            format!(
                "{see} A release is wanted when {WANTED_AT_ACCOUNTS} accounts at least {MIN_ACCOUNT_AGE_DAYS} days old ask for it within {WINDOW_DAYS} days."
            ),
        ),
    }
}

pub(crate) fn api_error(error: native::Error) -> ApiError {
    use native::Error::*;
    match error {
        InvalidName => ApiError::bad_request(
            "The project name is invalid.",
            "Use 2 to 39 lowercase letters, numbers or single hyphens.",
        ),
        UnsupportedToolchain(toolchain) => {
            let (message, next) = unsupported_toolchain_copy(&toolchain, "");
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsupported_toolchain",
                message,
                next,
            )
        }
        DraftMissing => ApiError::not_found(
            "QED could not find this draft.",
            "Open a draft created by the current account.",
        ),
        DraftLimit { limit, reset } => ApiError::account_limited(
            &crate::ratelimit::Decision {
                allowed: false,
                limit,
                remaining: 0,
                reset,
            },
            qed_core::db::account_limits::Limit::DraftsPerHour.what(),
        ),
        VerificationChanged | AlreadyPublished => ApiError::new(
            StatusCode::CONFLICT,
            "verification_changed",
            error.to_string(),
            "Refresh the draft, inspect the run and select a passing verification.",
        ),
        NoListableTheorems => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "no_listable_theorems",
            "This verification had no theorem QED can list.",
            "Check the proof and its assumptions, then upload a new revision.",
        ),
        InvalidEvidence => ApiError::unavailable(
            "QED could not confirm the evidence for this revision.",
            "View the draft status and contact QED support if this persists.",
        ),
        Reused => ApiError::new(
            StatusCode::CONFLICT,
            "reused_verification",
            "An identical earlier verification answered this draft; a release needs a run of the draft's own.",
            "Upload the same revision again with ?fresh=true (CLI: qed push --fresh), wait for its run to pass, then publish that verification.",
        )
        .mcp(
            "Call push_native_draft with the same project, revision and fresh: true, wait until get_native_draft shows a passing run of its own, then call publish_native_draft with that verification.",
        ),
        Database(error) => error.into(),
    }
}

pub(crate) fn body_error(error: JsonRejection) -> ApiError {
    ApiError::new(
        error.status(),
        "invalid_body",
        error.body_text(),
        "Send application/json with the expected fields.",
    )
}

pub(crate) fn no_store(status: StatusCode, value: impl Serialize) -> Response {
    let mut response = (status, Json(value)).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

#[derive(Serialize, schemars::JsonSchema)]
pub(crate) struct DraftReply {
    #[serde(flatten)]
    draft: native::Draft,
    status_url: String,
    run_url: Option<String>,
}

fn reply(draft: native::Draft) -> DraftReply {
    DraftReply {
        status_url: format!("/api/v1/native/drafts/{}", draft.id),
        run_url: draft
            .run_id
            .map(|run| format!("/api/v1/native/drafts/{}/runs/{run}", draft.id)),
        draft,
    }
}

/// `?fresh=true`: run the revision even when an identical earlier verification could answer it
/// (docs/verification.md, "Identical inputs").
#[derive(Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PushQuery {
    /// Run the revision even when an identical earlier verification could answer it.
    #[serde(default)]
    fresh: bool,
}

pub(crate) async fn push(
    State(state): State<Shared>,
    Owner(owner): Owner,
    Path(project): Path<String>,
    ApiQuery(query): ApiQuery<PushQuery>,
    body: JsonWithBytes<Revision>,
) -> Result<Response, ApiError> {
    let revision = match body.json {
        Ok(Json(revision)) => revision,
        Err(rejection) => {
            // A refused body counts against the same hourly limit as an accepted one before
            // anything is recorded.
            crate::account_limits::draft(&state, owner.id).await?;
            let (bytes, id) = (&body.bytes, owner.id);
            record_refused_toolchains(&state, bytes, false, "/source/toolchain", id, "native")
                .await;
            return Err(body_error(rejection));
        }
    };
    let (body, created) = push_reply(&state, &owner, &project, &revision, query.fresh).await?;
    // A new draft answered from an identical verification is finished already.
    let status = match (created, body.draft.reused_from.is_some()) {
        (true, true) => StatusCode::CREATED,
        (true, false) => StatusCode::ACCEPTED,
        (false, _) => StatusCode::OK,
    };
    let location = HeaderValue::from_str(&body.status_url).ok();
    let mut response = no_store(status, body);
    if let Some(location) = location {
        response.headers_mut().insert(header::LOCATION, location);
    }
    Ok(response)
}

pub(crate) async fn push_reply(
    state: &AppState,
    owner: &native::Account,
    project: &str,
    revision: &Revision,
    fresh: bool,
) -> Result<(DraftReply, bool), ApiError> {
    crate::account_limits::draft(state, owner.id).await?;
    let reuse = match fresh {
        true => native::Reuse::Never,
        false => native::Reuse::Allowed,
    };
    let (id, created) = native::enqueue_with(&state.db, owner, project, revision, reuse)
        .await
        .map_err(|e| api_error_at(&state.cfg.origin, e))?;
    Ok((draft_reply(state, owner.id, id).await?, created))
}

pub(crate) async fn draft_reply(
    state: &AppState,
    owner: Uuid,
    id: Uuid,
) -> Result<DraftReply, ApiError> {
    native::draft(&state.db, owner, id)
        .await
        .map(reply)
        .map_err(api_error)
}

pub(crate) async fn status(
    State(state): State<Shared>,
    Owner(owner): Owner,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    Ok(no_store(
        StatusCode::OK,
        draft_reply(&state, owner.id, id).await?,
    ))
}

/// A draft that changes no more by itself: verified, failed, a fault or skipped; or new or parked,
/// which change only when its owner sends it again or a sweep queues it, hours later at the
/// soonest.
fn settled(state: &str) -> bool {
    matches!(
        state,
        "verified" | "failed" | "fault" | "skipped" | "new" | "parked"
    )
}

/// The answer to a stream QED does not open: the client polls `GET /api/v1/native/drafts/{id}`.
fn stream_refused(refused: crate::live::Refused, id: Uuid) -> ApiError {
    let mut error = match refused {
        crate::live::Refused::Follower => ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_streams",
            format!(
                "This account follows {} drafts already.",
                crate::live::PER_FOLLOWER
            ),
            format!("Close a stream, or poll GET /api/v1/native/drafts/{id} meanwhile."),
        ),
        crate::live::Refused::Process | crate::live::Refused::Stopping => ApiError::unavailable(
            "QED follows as many drafts as it can right now.",
            format!(
                "Poll GET /api/v1/native/drafts/{id} meanwhile, and open the stream again later."
            ),
        ),
    };
    error.header("retry-after", crate::live::RETRY_AFTER.into());
    error
}

/// `GET /api/v1/native/drafts/{id}/events`: the draft's status as server-sent events (ADR 0055).
/// Each `draft` event carries what `GET /api/v1/native/drafts/{id}` answers, once at first and
/// again whenever that changes; the stream ends with the event of a settled draft, and when the
/// token is revoked or expires (`live::RECHECK_READS`). A draft another account owns, or none, is
/// the same 404 as there. An account has at most `live::PER_FOLLOWER` streams open.
pub(crate) async fn events(
    State(state): State<Shared>,
    Owner(owner): Owner,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    draft_reply(&state, owner.id, id).await?;
    let slot = state
        .changes
        .open(&format!("owner:{}", owner.id))
        .map_err(|refused| stream_refused(refused, id))?;
    let token = bearer(&headers).unwrap_or_default().to_string();
    let (reader, checker, owner) = (state.clone(), state.clone(), owner.id);
    let allowed = move || {
        let (st, token) = (checker.clone(), token.clone());
        async move {
            native::authenticate(&st.db, &token)
                .await
                .ok()
                .map(|account| account.is_some_and(|a| a.id == owner))
        }
    };
    let read = move || {
        let st = reader.clone();
        async move {
            match native::draft(&st.db, owner, id).await {
                Ok(d) => {
                    let (last, queued) = (settled(&d.state), d.state == "queued");
                    Ok(Some(crate::live::Read {
                        data: serde_json::to_value(reply(d)).unwrap_or_default(),
                        last,
                        every: if queued {
                            crate::live::QUEUED_EVERY
                        } else {
                            crate::live::RUNNING_EVERY
                        },
                    }))
                }
                Err(native::Error::DraftMissing) => Ok(None),
                Err(native::Error::Database(e)) => Err(e),
                Err(e) => {
                    tracing::warn!(error = %e, "reading a followed draft failed");
                    Ok(None)
                }
            }
        }
    };
    let events = crate::live::follow(&state.changes, slot, vec![id], "draft", read, allowed);
    Ok(crate::live::respond(events))
}

#[derive(Serialize, schemars::JsonSchema)]
pub(crate) struct DraftRunReply {
    run: native::DraftRun,
    steps: Vec<Value>,
}

pub(crate) async fn run(
    State(state): State<Shared>,
    Owner(owner): Owner,
    Path((draft, id)): Path<(Uuid, Uuid)>,
) -> Result<Response, ApiError> {
    Ok(no_store(
        StatusCode::OK,
        run_reply(&state, owner.id, draft, id).await?,
    ))
}

pub(crate) async fn run_reply(
    state: &AppState,
    owner: Uuid,
    draft: Uuid,
    id: Uuid,
) -> Result<DraftRunReply, ApiError> {
    let run = native::run(&state.db, owner, draft, id)
        .await
        .map_err(api_error)?;
    let steps = qed_core::read::runs::run_steps(&state.db, id).await?;
    let steps = steps
        .into_iter()
        .map(|step| {
            serde_json::json!({
                "name": step.name,
                "status": step.status,
                "reason": step.reason,
                "exit_code": step.exit_code,
            })
        })
        .collect();
    Ok(DraftRunReply { run, steps })
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublishRequest {
    verification_id: Uuid,
}

#[derive(Serialize, schemars::JsonSchema)]
pub(crate) struct PublishReply {
    id: Uuid,
    /// The release's stable short address, `/r/{id}`, which moves (308) to `page_url`.
    release_url: String,
    /// The release's page at its project's address, `/{handle}/{project}?release={id}`.
    page_url: String,
    api_url: String,
}

pub(crate) async fn publish(
    State(state): State<Shared>,
    Owner(owner): Owner,
    Path(id): Path<Uuid>,
    body: Result<Json<PublishRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(request) = body.map_err(body_error)?;
    Ok(no_store(
        StatusCode::OK,
        publication(&state, owner.id, id, request.verification_id).await?,
    ))
}

pub(crate) async fn publication(
    state: &AppState,
    owner: Uuid,
    draft: Uuid,
    verification: Uuid,
) -> Result<PublishReply, ApiError> {
    let id = native::publish(&state.db, owner, draft, verification)
        .await
        .map_err(api_error)?;
    let address = native::release_address(&state.db, id)
        .await?
        .ok_or_else(|| api_error(native::Error::InvalidEvidence))?;
    Ok(PublishReply {
        id,
        release_url: state.cfg.url(&format!("/r/{id}")),
        page_url: state.cfg.url(&release_path(&address, id)),
        api_url: state.cfg.url(&format!("/api/v1/native/releases/{id}")),
    })
}

pub(crate) async fn release(
    State(state): State<Shared>,
    Path(id): Path<Uuid>,
) -> Result<Json<native::Release>, ApiError> {
    Ok(Json(public_release(&state, id).await?))
}

pub(crate) async fn public_release(
    state: &AppState,
    id: Uuid,
) -> Result<native::Release, ApiError> {
    native::release(&state.db, id)
        .await
        .map_err(api_error)?
        .ok_or_else(|| {
            ApiError::not_found(
                "QED could not find this release.",
                "Use the published release link.",
            )
        })
}

/// The page of release `id` of the QED project at `address`: the project's page with the
/// release pinned, so that a link names one exact revision and its evidence.
pub(crate) fn release_path(address: &str, id: Uuid) -> String {
    format!("{}?release={id}", qed_core::address::project_path(address))
}

/// The address of a page's Markdown copy: `.md` after the path, before the query.
pub(crate) fn markdown_path(path: &str) -> String {
    match path.split_once('?') {
        Some((p, q)) => format!("{p}.md?{q}"),
        None => format!("{path}.md"),
    }
}

/// The Markdown copy of a release page, for agents.
fn release_markdown(state: &AppState, p: &ReleasePage) -> String {
    let mut md = format!(
        "# {} / {}

",
        p.account, p.project
    );
    md.push_str(&format!(
        "A Lean revision published on QED on {}, with {}.",
        p.published_date,
        crate::util::plural(p.theorems.len() as i64, "theorem", "theorems")
    ));
    if p.withdrawn {
        md.push_str(
            " A later verification rejected this revision. Its source and evidence stay available.",
        );
    }
    md.push_str("\n\nQED checked these Lean statements. It did not check whether they mean what their authors or any informal text say.\n\n");
    md.push_str(&format!(
        "- Lean: {}\n- Revision: {}\n",
        p.toolchain, p.digest
    ));
    if let Some(c) = &p.citation {
        md.push_str(&format!(
            "- Formalizes, as the author says: {}\n",
            c.locator
        ));
    }
    md.push_str(&format!(
        "- Source: {}\n- Evidence: {}\n\n## Theorems\n\n",
        state.cfg.url(&p.download),
        state.cfg.url(&p.api)
    ));
    for t in &p.theorems {
        let status = match (p.withdrawn, t.status.as_str()) {
            (true, s) => format!("withdrawn, was {s}"),
            (false, "verified") => "verified".into(),
            (false, _) => "conditional".into(),
        };
        md.push_str(&format!(
            "### [{}]({})\n\nStatus: {status}.{}\n\n{}\n\n",
            crate::render::md_link_text(&t.name),
            state.cfg.url(&markdown_path(&p.theorem_path(&t.name))),
            if t.axioms.is_empty() {
                String::new()
            } else {
                format!(" Axioms: {}.", t.axioms.join(", "))
            },
            crate::render::md_fence("lean", &t.statement)
        ));
    }
    md
}

#[derive(Template)]
#[template(path = "native_release.html")]
struct ReleasePage {
    meta: crate::pages::Meta,
    chrome: crate::pages::Chrome,
    id: Uuid,
    address: String,
    account: String,
    project: String,
    published_at: String,
    published_date: String,
    digest: String,
    toolchain: String,
    citation: Option<qed_source::Citation>,
    download: String,
    api: String,
    theorems: Vec<native::ReleasedTheorem>,
    withdrawn: bool,
}

impl ReleasePage {
    fn theorem_path(&self, name: &str) -> String {
        crate::proof_graph::path(&self.address, self.id, name)
    }
}

/// The 404 page of a release QED does not have.
fn missing_release(state: &AppState, path: &str) -> Response {
    crate::pages::PageError::not_found(
        "QED could not find this release.",
        "Use the published release link.",
    )
    .render(state, path)
}

/// `/r/{id}`: the old address of a release moves to its project's page (308).
pub(crate) async fn moved(State(state): State<Shared>, Path(id): Path<Uuid>) -> Response {
    let path = format!("/r/{id}");
    match native::release_address(&state.db, id).await {
        Ok(Some(address)) => crate::moved(&release_path(&address, id)),
        Ok(None) => missing_release(&state, &path),
        Err(error) => crate::pages::PageError::Db(error).render(&state, &path),
    }
}

/// The page of release `id` of the QED project at `address`.
pub(crate) async fn page(state: &AppState, address: &str, id: Uuid, as_markdown: bool) -> Response {
    use crate::pages::{Chrome, Meta, PageError, html};
    let path = release_path(address, id);
    let release = match native::release(&state.db, id).await {
        Ok(Some(release)) => release,
        Ok(None) => return missing_release(state, &path),
        Err(native::Error::Database(error)) => return PageError::Db(error).render(state, &path),
        Err(error) => return api_error(error).into_response(),
    };
    let Ok(revision) = serde_json::from_value::<Revision>(release.revision) else {
        return api_error(native::Error::InvalidEvidence).into_response();
    };
    let title = format!("{} / {}", release.account, release.project);
    let download = format!("/r/{id}/source.json");
    let mut meta = Meta::new(
        state,
        &path,
        &title,
        &format!(
            "{title}, a Lean revision published on QED with its verification evidence, its source and the results it lists."
        ),
    );
    meta = meta.ld(serde_json::json!({
        "@type": "SoftwareSourceCode",
        "name": title,
        "url": state.cfg.url(&path),
        "datePublished": release.published_at.to_rfc3339(),
        "programmingLanguage": "Lean 4",
        "codeRepository": state.cfg.url(&download),
    }));
    if release.withdrawn {
        meta = meta.noindex();
    }
    meta.markdown = Some(markdown_path(&path));
    let page = ReleasePage {
        meta,
        chrome: Chrome::new(state, ""),
        id,
        address: address.to_string(),
        account: release.account,
        project: release.project,
        published_at: release.published_at.to_rfc3339(),
        published_date: release.published_at.date_naive().to_string(),
        digest: revision.id().into(),
        toolchain: revision.toolchain().into(),
        citation: revision.citation().cloned(),
        download,
        api: format!("/api/v1/native/releases/{id}"),
        theorems: release.results,
        withdrawn: release.withdrawn,
    };
    let robots = page.withdrawn.then_some("noindex, follow");
    if as_markdown {
        return crate::pages::markdown(
            release_markdown(state, &page),
            &page.meta.canonical,
            robots,
        );
    }
    html(&page, robots)
}

pub(crate) async fn download(
    State(state): State<Shared>,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let release = native::release(&state.db, id)
        .await
        .map_err(api_error)?
        .ok_or_else(|| {
            ApiError::not_found(
                "QED could not find this release.",
                "Use the published release link.",
            )
        })?;
    let mut response = Json(release.revision).into_response();
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static(r#"attachment; filename="proof.qed.json""#),
    );
    Ok(response)
}

/// The page a path names in a QED project with published releases: `/{handle}/{project}` shows
/// a release and `/{handle}/{project}/{name}` a theorem in it. `?release={id}` picks the release,
/// which must be the project's; without it, the latest. QED projects are private until a release
/// is published, so `qed_core::read::resolve` does not find them. `None` when the path names no
/// such page.
///
/// A last segment ending in `.md`, or `Accept: text/markdown`, asks for the page's Markdown copy,
/// when the name without `.md` is the one that exists.
pub(crate) async fn at_path(
    state: &Shared,
    uri: &Uri,
    parts: &[&str],
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    let [first, project, rest @ ..] = parts else {
        return None;
    };
    let mut as_markdown = crate::pages::wants_markdown(headers);
    let owner = qed_core::address::address_of_path(first)?;
    let mut address = format!("{owner}/{project}");
    let mut release = None;
    for (key, value) in url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()) {
        if key == "release" {
            release = Some(Uuid::parse_str(&value).ok()?);
        }
    }
    let mut found = native::release_at(&state.db, &address, release).await;
    if rest.is_empty()
        && matches!(found, Ok(None))
        && let Some(stem) = project.strip_suffix(".md")
    {
        address = format!("{owner}/{stem}");
        found = native::release_at(&state.db, &address, release).await;
        as_markdown = true;
    }
    let id = match found {
        Ok(id) => id?,
        Err(error) => return Some(crate::pages::PageError::Db(error).render(state, uri.path())),
    };
    if rest.is_empty() {
        return Some(page(state, &address, id, as_markdown).await);
    }
    let mut name = rest.join("/");
    if let Some(stem) = name.strip_suffix(".md").map(str::to_string) {
        let listed = |n: String| async move { native::release_lists(&state.db, id, &n).await };
        match (listed(name.clone()).await, listed(stem.clone()).await) {
            (Ok(false), Ok(true)) => {
                name = stem;
                as_markdown = true;
            }
            (Err(error), _) | (_, Err(error)) => {
                return Some(crate::pages::PageError::Db(error).render(state, uri.path()));
            }
            _ => {}
        }
    }
    Some(crate::proof_graph::page(state, &address, id, &name, as_markdown).await)
}

#[cfg(test)]
mod tests {
    use super::unsupported_toolchain_copy as copy;

    const ORIGIN: &str = "https://qedsquare.com";
    const SEE: &str = "See https://qedsquare.com/toolchains for the releases QED checks.";

    #[test]
    fn a_release_or_candidate_is_told_the_request_is_recorded_and_the_rule() {
        let (m, n) = copy("leanprover/lean4:v4.99.0", ORIGIN);
        assert_eq!(
            m,
            "QED does not check Lean 4.99.0 yet. QED recorded your request."
        );
        assert_eq!(
            n,
            format!(
                "{SEE} A release is wanted when 3 accounts at least 7 days old ask for it within 180 days."
            )
        );
        let (m, _) = copy(" leanprover/lean4:v4.99.0-rc1 ", ORIGIN);
        assert_eq!(
            m,
            "QED does not check Lean 4.99.0-rc1 yet. QED recorded your request."
        );
    }

    #[test]
    fn a_nightly_or_fork_is_not_promised_a_count() {
        let (m, n) = copy("leanprover/lean4-nightly:nightly-2026-01-01", ORIGIN);
        assert_eq!(
            m,
            "QED does not check leanprover/lean4-nightly:nightly-2026-01-01: nightly toolchains are not served."
        );
        assert_eq!(n, SEE);
        let (m, _) = copy("someone/lean4:v4.1.0", ORIGIN);
        assert_eq!(
            m,
            "QED does not check someone/lean4:v4.1.0: only leanprover/lean4 releases are served."
        );
    }
}
