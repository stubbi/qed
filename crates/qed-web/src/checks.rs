//! Check-only submissions over HTTP (ADR 0056, Work 7): a client uploads the delta export it
//! compiled and exported itself, then asks QED's kernels to check it. QED compiles nothing.
//!
//! - `PUT /api/v1/exports/{sha256}` streams an export to the blob store. The intake scan
//!   (`qed_source::check::Scanner`) refuses it at the first limit of decision 1 it passes, while
//!   it streams, so no export is held whole. An account uploads the same bytes once.
//! - `POST /api/v1/checks` asks for a check of an uploaded export, and `GET /api/v1/checks/…`
//!   reads checks. A check over its account's cap waits as `queued` for 60 s at most.
//! - Batch items of `kind: "export"` on `POST /api/v1/verification-batches` (see
//!   `verification_batches`) wait their turn on the batch path, without a cap.
//!
//! Everything is off unless `QED_EXPORT_CHECKS` names the environment: requests then end with
//! `export_checks_off` and nothing is recorded.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{ConnectInfo, FromRequestParts, Path, Request, State, rejection::JsonRejection};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header, request::Parts};
use axum::response::Response;
use futures::StreamExt;
use qed_core::blob::BlobStore;
use qed_core::checks::{CheckRuns, Registry, Unavailable};
use qed_core::db::checks as db;
use qed_source::check::{
    self as rules, CheckRequest, ExportSummary, MAX_EXPORT_BYTES, Refusal, Scanner,
};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Notify, Semaphore};
use uuid::Uuid;

use crate::api::{ApiError, ApiQuery};
use crate::native::{body_error, no_store};
use crate::ratelimit::{self, Limit};
use crate::state::{AppState, Shared};

/// Uploads one process streams at once. Each holds at most one line of the export (1 MiB), the
/// depth of each expression (4 bytes each), and what the blob store needs to send it, at most the
/// export (16 MiB): two keep the site's 256 MiB well clear.
pub const UPLOADS: usize = 2;
/// How long an upload may send nothing before QED stops reading it.
pub const UPLOAD_IDLE: Duration = Duration::from_secs(30);
/// How often each process looks for checks to start or end.
pub const SWEEP_EVERY: Duration = Duration::from_secs(1);
/// The body of `POST /api/v1/checks`: the source (256 KiB) as JSON escapes it, and the rest.
pub const MAX_REQUEST_BYTES: usize = 2 << 20;

/// Check requests per account (`POST /api/v1/checks`, the MCP tool).
const CHECKS: Limit = Limit {
    name: "checks",
    limit: 600,
    window: 60,
};
/// Export uploads per account.
const EXPORTS: Limit = Limit {
    name: "exports",
    limit: 600,
    window: 60,
};

/// What the site needs for checks: where they are on, the run kind and registry it calls, and
/// where exports go.
pub struct Checks {
    /// The environments QED takes checks in (`QED_EXPORT_CHECKS`). Empty: off.
    pub environments: BTreeSet<String>,
    pub runs: Arc<dyn CheckRuns>,
    pub registry: Arc<dyn Registry>,
    /// Where uploaded exports go, by SHA-256. Checks stay off without it.
    pub store: Option<Arc<dyn BlobStore>>,
    /// Where an upload is written while it streams, before it goes to the store.
    pub staging: PathBuf,
    pub uploads: Arc<Semaphore>,
    /// Wakes the sweep early: after a batch with checks, or a check that ended a wait.
    pub wake: Arc<Notify>,
}

impl Default for Checks {
    fn default() -> Self {
        Checks::off()
    }
}

impl Checks {
    /// Off: no environment, nothing to call.
    pub fn off() -> Checks {
        Checks {
            environments: BTreeSet::new(),
            runs: Arc::new(Unavailable),
            registry: Arc::new(Unavailable),
            store: None,
            staging: std::env::temp_dir(),
            uploads: Arc::new(Semaphore::new(UPLOADS)),
            wake: Arc::new(Notify::new()),
        }
    }

    /// On in `environments`, with these adapters.
    pub fn on(
        environments: impl IntoIterator<Item = String>,
        runs: Arc<dyn CheckRuns>,
        registry: Arc<dyn Registry>,
        store: Arc<dyn BlobStore>,
    ) -> Checks {
        Checks {
            environments: environments.into_iter().collect(),
            runs,
            registry,
            store: Some(store),
            ..Checks::off()
        }
    }

    /// Whether QED takes checks in `environment`.
    pub fn enabled(&self, environment: &str) -> bool {
        self.store.is_some() && self.environments.contains(environment)
    }

    /// Whether QED takes checks in any environment.
    pub fn any(&self) -> bool {
        self.store.is_some() && !self.environments.is_empty()
    }
}

/// The answer for a check kind that is off.
pub fn off(environment: Option<&str>) -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "export_checks_off",
        match environment {
            Some(e) => format!("QED does not take checks of submitted exports in {e}."),
            None => "QED does not take checks of submitted exports yet.".into(),
        },
        "Send the Lean source to be compiled and checked instead: POST /api/v1/native/projects/{project}/drafts, or a verification batch item of kind source or pair.",
    )
    .mcp("Call push_native_draft with the Lean source instead.")
}

/// The refusal of a limit or a field, as an API error.
pub fn refused(r: Refusal) -> ApiError {
    let status = match r.code {
        "export_too_large" | "export_line_too_long" | "source_too_large" => {
            StatusCode::PAYLOAD_TOO_LARGE
        }
        "invalid_check" => StatusCode::BAD_REQUEST,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    ApiError::new(status, r.code, r.message, r.next)
}

/// A refusal whose code came from the database or the run kind, as an API error.
pub fn reason(r: &qed_core::checks::Reason) -> ApiError {
    const CODES: &[&str] = &[
        "export_not_uploaded",
        "registry_module_unknown",
        "closure_too_large",
        "export_checks_off",
        "environment_defect",
        "entry_not_counted",
    ];
    let code = CODES
        .iter()
        .find(|c| **c == r.code)
        .copied()
        .unwrap_or("check_refused");
    ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        code,
        r.message.clone(),
        r.next.clone(),
    )
}

fn not_uploaded(sha256: &str) -> ApiError {
    ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "export_not_uploaded",
        format!("This account uploaded no export with SHA-256 {sha256}."),
        format!("Upload it first: PUT /api/v1/exports/{sha256} with the export as the body."),
    )
}

/// The account a check request comes from: a QED access token (`qed_…`) or a verification
/// client credential (`qedv_…`), whose grant also names the environments it may use.
pub struct Owner {
    pub id: Uuid,
    pub environments: Option<Vec<String>>,
}

impl FromRequestParts<Shared> for Owner {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &Shared) -> Result<Self, ApiError> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<std::net::SocketAddr>>()
            .map(|info| info.0);
        let ip = crate::net::client_ip(&parts.headers, peer, state.cfg.trust_proxy);
        authenticate(state, Some(&parts.headers), &ip).await
    }
}

pub async fn authenticate(
    state: &AppState,
    headers: Option<&HeaderMap>,
    ip: &str,
) -> Result<Owner, ApiError> {
    let token = headers.and_then(bearer).ok_or_else(unauthenticated)?;
    let limit = state
        .limiter
        .hit(ratelimit::READ, &format!("native-auth:{ip}"));
    if !limit.allowed {
        return Err(ApiError::limited(
            &limit,
            "authentication requests a minute",
        ));
    }
    owner_of(&state.db, token)
        .await?
        .ok_or_else(unauthenticated)
}

/// The account a current token belongs to, of either kind.
async fn owner_of(db: &sqlx::PgPool, token: &str) -> Result<Option<Owner>, sqlx::Error> {
    use qed_core::db::{native, verification_batches as vb};
    if token.starts_with("qedv_") {
        return match vb::client(db, token).await {
            Ok((id, environments)) => Ok(Some(Owner {
                id,
                environments: Some(environments),
            })),
            Err(vb::Error::Database(e)) => Err(e),
            Err(_) => Ok(None),
        };
    }
    match native::authenticate(db, token).await {
        Ok(account) => Ok(account.map(|a| Owner {
            id: a.id,
            environments: None,
        })),
        Err(native::Error::Database(e)) => Err(e),
        Err(_) => Ok(None),
    }
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
        .map(|(_, t)| t)
}

fn unauthenticated() -> ApiError {
    let mut error = ApiError::new(
        StatusCode::UNAUTHORIZED,
        "authentication_required",
        "A current QED access token (qed_…) or verification client credential (qedv_…) is required.",
        "Send it in the Authorization header using Bearer authentication.",
    );
    error.header("www-authenticate", "Bearer realm=\"QED\"".into());
    error
}

fn per_account(state: &AppState, limit: Limit, owner: Uuid, what: &str) -> Result<(), ApiError> {
    let d = state.limiter.hit(limit, &owner.to_string());
    if d.allowed {
        Ok(())
    } else {
        let mut e = ApiError::limited(&d, what);
        e.message = format!("This account has used its {} {what} for this window.", d.limit);
        Err(e)
    }
}

/// `PUT /api/v1/exports/{sha256}` and `GET`'s answer: what QED found in an uploaded export.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ExportReply {
    #[serde(flatten)]
    pub export: ExportSummary,
    /// Where to ask for a check of it.
    pub checks_url: String,
}

fn export_reply(export: ExportSummary) -> ExportReply {
    ExportReply {
        export,
        checks_url: "/api/v1/checks".into(),
    }
}

fn sha_param(sha256: &str) -> Result<(), ApiError> {
    if sha256.len() == 64
        && sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(())
    } else {
        Err(ApiError::bad_request(
            "The address must end in the export's SHA-256: 64 lowercase hexadecimal digits.",
            "Compute it with sha256sum and send PUT /api/v1/exports/{sha256}.",
        ))
    }
}

/// `GET /api/v1/exports/{sha256}`: whether this account uploaded the export, and what QED found.
pub async fn get_export(
    State(st): State<Shared>,
    owner: Owner,
    Path(sha256): Path<String>,
) -> Result<Response, ApiError> {
    sha_param(&sha256)?;
    match db::export(&st.db, owner.id, &sha256).await? {
        Some(e) => Ok(no_store(StatusCode::OK, export_reply(e))),
        None => Err(ApiError::not_found(
            format!("This account uploaded no export with SHA-256 {sha256}."),
            format!("Upload it: PUT /api/v1/exports/{sha256} with the export as the body."),
        )),
    }
}

/// `PUT /api/v1/exports/{sha256}`: stream an export to the blob store.
pub async fn put_export(
    State(st): State<Shared>,
    owner: Owner,
    Path(sha256): Path<String>,
    request: Request,
) -> Result<Response, ApiError> {
    if !st.checks.any() {
        return Err(off(None));
    }
    sha_param(&sha256)?;
    per_account(&st, EXPORTS, owner.id, "export uploads")?;
    // The same bytes again: nothing to read.
    if let Some(e) = db::export(&st.db, owner.id, &sha256).await? {
        return Ok(no_store(StatusCode::OK, export_reply(e)));
    }
    let declared = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|n| n > MAX_EXPORT_BYTES) {
        return Err(refused(rules::too_large()));
    }
    let Ok(_permit) = st.checks.uploads.clone().try_acquire_owned() else {
        let mut e = ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "uploads_busy",
            "QED is reading as many exports as it can at once.",
            "Send the upload again in a second.",
        );
        e.header("retry-after", "1".into());
        return Err(e);
    };
    let (summary, file) = receive(&st.checks.staging, request).await?;
    if summary.sha256 != sha256 {
        return Err(ApiError::bad_request(
            format!(
                "The export's bytes hash to {}, not to the SHA-256 in the address.",
                summary.sha256
            ),
            "Send the file unchanged to PUT /api/v1/exports/{its SHA-256}.",
        ));
    }
    let Some(store) = st.checks.store.as_ref() else {
        return Err(off(None));
    };
    let stored = store.put_file(file.path()).await.map_err(|e| {
        tracing::error!(error = %e, "storing an uploaded export failed");
        ApiError::unavailable(
            "QED could not store the export.",
            "Send the upload again in a minute.",
        )
    })?;
    if stored != summary.sha256 {
        tracing::error!(stored, scanned = %summary.sha256, "an export changed while it was stored");
        return Err(ApiError::unavailable(
            "QED could not store the export.",
            "Send the upload again in a minute.",
        ));
    }
    let created = db::record_export(&st.db, owner.id, &summary).await?;
    Ok(no_store(
        if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        export_reply(summary),
    ))
}

/// Read an upload into a staging file through the scanner, which refuses it at the first limit.
async fn receive(
    staging: &std::path::Path,
    request: Request,
) -> Result<(ExportSummary, tempfile::NamedTempFile), ApiError> {
    let unavailable = |e: std::io::Error| {
        tracing::error!(error = %e, "staging an upload failed");
        ApiError::unavailable(
            "QED could not stage the upload.",
            "Send it again in a minute.",
        )
    };
    let staged = tempfile::Builder::new()
        .prefix("qed-export-")
        .tempfile_in(staging)
        .map_err(unavailable)?;
    let mut out = tokio::fs::File::from_std(staged.reopen().map_err(unavailable)?);
    let mut scanner = Scanner::new();
    let mut body = request.into_body().into_data_stream();
    loop {
        let next = tokio::time::timeout(UPLOAD_IDLE, body.next())
            .await
            .map_err(|_| {
                ApiError::new(
                    StatusCode::REQUEST_TIMEOUT,
                    "upload_timeout",
                    format!(
                        "The upload sent nothing for {} s.",
                        UPLOAD_IDLE.as_secs()
                    ),
                    "Send the export again in one request.",
                )
            })?;
        let Some(chunk) = next else { break };
        let chunk = chunk.map_err(|e| {
            ApiError::bad_request(
                format!("The upload broke off: {e}."),
                "Send the export again.",
            )
        })?;
        scanner.feed(&chunk).map_err(refused)?;
        out.write_all(&chunk).await.map_err(unavailable)?;
    }
    out.flush().await.map_err(unavailable)?;
    out.sync_data().await.map_err(unavailable)?;
    let summary = scanner.finish().map_err(refused)?;
    Ok((summary, staged))
}

/// A check, with where to read it.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct CheckReply {
    #[serde(flatten)]
    pub check: db::Check,
    pub status_url: String,
    /// Server-sent events of the check's state, until it ends.
    pub events_url: String,
    /// The sealed verification, once the check ended with one.
    pub verification_url: Option<String>,
}

pub fn reply(check: db::Check) -> CheckReply {
    CheckReply {
        status_url: format!("/api/v1/checks/{}", check.id),
        events_url: format!("/api/v1/checks/{}/events", check.id),
        verification_url: check
            .verification_id
            .map(|v| format!("/api/v1/verifications/{v}")),
        check,
    }
}

/// Everything intake checks before it records a check: the field rules, the environment, the
/// export the account uploaded, its header's imports and the registry closure's limit.
pub async fn admissible(
    st: &AppState,
    owner: &Owner,
    request: &CheckRequest,
) -> Result<ExportSummary, ApiError> {
    request.validate().map_err(refused)?;
    gate(st, owner, &request.environment)?;
    let export = db::export(&st.db, owner.id, &request.export_sha256)
        .await?
        .ok_or_else(|| not_uploaded(&request.export_sha256))?;
    within_closure(st, owner.id, request, &export).await?;
    Ok(export)
}

/// The same for every check item of a verification batch, before anything is recorded: one
/// refused item refuses the batch, its message naming the item.
pub async fn admissible_batch(
    st: &AppState,
    owner: Uuid,
    batch: &qed_source::verification::Batch,
) -> Result<(), ApiError> {
    let owner = Owner {
        id: owner,
        environments: None,
    };
    for item in &batch.items {
        let qed_source::verification::Input::Export(spec) = &item.input else {
            continue;
        };
        let request = spec.request(&item.environment);
        admissible(st, &owner, &request).await.map_err(|mut e| {
            e.message = format!("Item {}: {}", item.key, e.message);
            e
        })?;
    }
    Ok(())
}

fn gate(st: &AppState, owner: &Owner, environment: &str) -> Result<(), ApiError> {
    let granted = owner
        .environments
        .as_ref()
        .is_none_or(|e| e.iter().any(|e| e == environment));
    if st.checks.enabled(environment) && granted {
        Ok(())
    } else {
        Err(off(Some(environment)))
    }
}

/// The request's registry imports are imports of the export, the account may see each, and the
/// closure they bring stays within decision 1's limits.
async fn within_closure(
    st: &AppState,
    owner: Uuid,
    request: &CheckRequest,
    export: &ExportSummary,
) -> Result<(), ApiError> {
    if let Some(name) = request
        .fields
        .imports
        .keys()
        .find(|name| !export.imports.contains(name))
    {
        return Err(refused(Refusal {
            code: "invalid_check",
            message: format!("imports names {name}, which the export's header does not import."),
            next: "Name only the export's own imports that are registry modules.".into(),
        }));
    }
    let modules: Vec<String> = request.fields.imports.values().cloned().collect();
    let closure = if modules.is_empty() {
        rules::Closure::default()
    } else {
        let resolved = st
            .checks
            .registry
            .closure(owner, &request.environment, &modules)
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "the registry could not resolve a check's imports");
                ApiError::unavailable(
                    "QED could not read the registry modules this check imports.",
                    "Send the request again in a minute.",
                )
            })?;
        if let Some(hash) = resolved.unknown.first() {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "registry_module_unknown",
                format!("QED has no registry module {hash} that this account may import."),
                "Import a registry module of this account or a public one, by the hash its check returned.",
            ));
        }
        resolved.closure
    };
    rules::check_closure(export, closure).map_err(refused)
}

/// Record a lane check and start it if its account has room. Returns the check and whether it is
/// new.
pub async fn submit(
    st: &AppState,
    owner: &Owner,
    request: &CheckRequest,
) -> Result<(CheckReply, bool), ApiError> {
    per_account(st, CHECKS, owner.id, "check requests")?;
    admissible(st, owner, request).await?;
    let (id, created) = db::submit(&st.db, owner.id, request)
        .await
        .map_err(|e| match e {
            db::Error::UnknownExport(sha) => not_uploaded(&sha),
            db::Error::Database(e) => e.into(),
        })?;
    db::admit(&st.db, st.checks.runs.as_ref(), owner.id, true).await?;
    let check = db::get(&st.db, owner.id, id)
        .await?
        .ok_or_else(missing)?;
    Ok((reply(check), created))
}

fn missing() -> ApiError {
    ApiError::not_found(
        "QED could not find this check.",
        "Read a check this account made: GET /api/v1/checks lists them.",
    )
}

/// `POST /api/v1/checks`.
pub async fn post(
    State(st): State<Shared>,
    owner: Owner,
    body: Result<Json<CheckRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(request) = body.map_err(body_error)?;
    let (reply, created) = submit(&st, &owner, &request).await?;
    let location = HeaderValue::from_str(&reply.status_url).ok();
    let mut response = no_store(
        if created {
            StatusCode::ACCEPTED
        } else {
            StatusCode::OK
        },
        reply,
    );
    if let Some(location) = location {
        response.headers_mut().insert(header::LOCATION, location);
    }
    Ok(response)
}

/// `GET /api/v1/checks/{id}`.
pub async fn get(
    State(st): State<Shared>,
    owner: Owner,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let check = db::get(&st.db, owner.id, id)
        .await?
        .ok_or_else(missing)?;
    Ok(no_store(StatusCode::OK, reply(check)))
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    state: Option<String>,
    cursor: Option<Uuid>,
    limit: Option<i64>,
}

/// `GET /api/v1/checks`: a page of the account's checks.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct CheckList {
    pub checks: Vec<CheckReply>,
    /// Pass as `cursor` for the next page; null on the last.
    pub next_cursor: Option<Uuid>,
}

pub async fn list(
    State(st): State<Shared>,
    owner: Owner,
    ApiQuery(q): ApiQuery<ListQuery>,
) -> Result<Response, ApiError> {
    if let Some(state) = &q.state
        && !matches!(state.as_str(), "queued" | "running" | "ended")
    {
        return Err(ApiError::bad_request(
            format!("state {state} is not a check's state."),
            "Use queued, running or ended, or leave it out.",
        ));
    }
    let limit = q.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return Err(ApiError::bad_request(
            "limit must be from 1 to 200.",
            "Send a smaller limit and follow next_cursor.",
        ));
    }
    let checks = db::list(&st.db, owner.id, q.state.as_deref(), q.cursor, limit + 1).await?;
    let more = checks.len() as i64 > limit;
    let checks: Vec<CheckReply> = checks.into_iter().take(limit as usize).map(reply).collect();
    let next_cursor = more.then(|| checks.last().map(|c| c.check.id)).flatten();
    Ok(no_store(
        StatusCode::OK,
        CheckList {
            checks,
            next_cursor,
        },
    ))
}

/// `GET /api/v1/checks/{id}/events`: the check's state as server-sent events, as a draft's.
pub async fn events(
    State(st): State<Shared>,
    owner: Owner,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    db::get(&st.db, owner.id, id).await?.ok_or_else(missing)?;
    let slot = st
        .changes
        .open(&format!("owner:{}", owner.id))
        .map_err(|refused| {
            let mut e = match refused {
                crate::live::Refused::Follower => ApiError::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too_many_streams",
                    format!(
                        "This account follows {} checks and drafts already.",
                        crate::live::PER_FOLLOWER
                    ),
                    format!("Close a stream, or poll GET /api/v1/checks/{id} meanwhile."),
                ),
                _ => ApiError::unavailable(
                    "QED follows as many checks as it can right now.",
                    format!("Poll GET /api/v1/checks/{id} meanwhile."),
                ),
            };
            e.header("retry-after", crate::live::RETRY_AFTER.into());
            e
        })?;
    let token = bearer(&headers).unwrap_or_default().to_string();
    let (reader, checker, owner_id) = (st.clone(), st.clone(), owner.id);
    let read = move || {
        let st = reader.clone();
        async move {
            Ok::<_, sqlx::Error>(db::get(&st.db, owner_id, id).await?.map(|c| {
                let (last, queued) = (c.state == "ended", c.state == "queued");
                crate::live::Read {
                    data: serde_json::to_value(reply(c)).unwrap_or_default(),
                    last,
                    every: if queued {
                        crate::live::QUEUED_EVERY
                    } else {
                        crate::live::RUNNING_EVERY
                    },
                }
            }))
        }
    };
    // A revoked token or credential ends the stream, as a draft's.
    let allowed = move || {
        let (st, token) = (checker.clone(), token.clone());
        async move {
            owner_of(&st.db, &token)
                .await
                .ok()
                .map(|o| o.is_some_and(|o| o.id == owner_id))
        }
    };
    let events = crate::live::follow(&st.changes, slot, vec![id], "check", read, allowed);
    Ok(crate::live::respond(events))
}

/// One pass of admission over every account (`qed_core::db::checks::sweep`).
pub async fn sweep_once(st: &AppState) -> Result<db::Moved, sqlx::Error> {
    db::sweep(&st.db, st.checks.runs.as_ref()).await
}

/// Sweep every [`SWEEP_EVERY`], or when woken, for as long as the process runs.
pub async fn sweep_forever(st: Shared) {
    loop {
        tokio::select! {
            _ = tokio::time::sleep(SWEEP_EVERY) => {}
            _ = st.checks.wake.notified() => {}
        }
        match sweep_once(&st).await {
            Ok(m) if m != db::Moved::default() => {
                tracing::info!(started = m.started, refused = m.refused, ended = m.ended, expired = m.expired, "checks moved");
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "the check sweep failed"),
        }
    }
}
