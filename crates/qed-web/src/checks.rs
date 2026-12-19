//! Check-only submissions over HTTP (ADR 0056, Work 7): a client uploads the delta export it
//! compiled and exported itself, then asks QED's kernels to check it. QED compiles nothing.
//!
//! - `PUT /api/v1/exports/{sha256}` streams an export to the blob store. The intake scan
//!   (`qed_source::check::Scanner`) refuses it at the first limit of decision 1 it passes, while
//!   it streams, so no export is held whole. An account uploads the same bytes once.
//! - `POST /api/v1/checks` asks for a check of an uploaded export, and `GET /api/v1/checks/…`
//!   reads checks. Intake checks every limit of decision 1, the registry closure's included,
//!   stores the source, and hands the request to `db::export_checks::create` (Work 6), which
//!   applies the account's cap and the `queued` state with its 60 s deadline.
//! - Batch items of `kind: "export"` on `POST /api/v1/verification-batches` run on the batch path
//!   ([`admissible_batch`], [`make_batch_checks`]).
//!
//! Everything is off unless `QED_EXPORT_CHECKS` names the environment: requests then end with
//! `export_checks_off` and nothing is recorded.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::extract::{
    ConnectInfo, FromRequestParts, Path, Request, State, rejection::JsonRejection,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header, request::Parts};
use axum::response::Response;
use futures::StreamExt;
use qed_core::blob::BlobStore;
use qed_core::db::checks as db;
use qed_core::db::export_checks::{self as runs, CreateError};
use qed_core::db::registry_entries as registry;
use qed_core::export_check::{self as kind, Serving, Stored, Via};
use qed_core::registry_entries::{self as closure_rules, Scope, Sizes};
use qed_source::check::{
    self as rules, CheckRequest, ExportSummary, MAX_EXPORT_BYTES, Refusal, Scanner,
};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

use crate::api::{ApiError, ApiQuery};
use crate::native::{body_error, no_store};
use crate::ratelimit::Limit;
use crate::state::{AppState, Shared};

/// Uploads one process streams at once. Each holds at most one line of the export (1 MiB) and its
/// parsed values (`MAX_LINE_VALUES`, a few MiB), the depth of each expression (4 bytes each), and
/// what the blob store needs to send it, at most the export (16 MiB): two keep the site's 256 MiB
/// well clear. Each account streams one upload at a time.
pub const UPLOADS: usize = 2;
/// How long an upload may send nothing before QED stops reading it.
pub const UPLOAD_IDLE: Duration = Duration::from_secs(30);
/// How long a whole upload may take: 16 MiB at 140 KB a second. Well under the proxy's 600 s, so
/// a slow sender frees its slot.
pub const UPLOAD_DEADLINE: Duration = Duration::from_secs(120);
/// How long an upload waits for one of the process's slots before it is told to come back.
pub const UPLOAD_WAIT: Duration = Duration::from_secs(5);
/// The body of `POST /api/v1/checks`: the source (256 KiB) as JSON escapes it, and the rest.
pub const MAX_REQUEST_BYTES: usize = 2 << 20;
/// Sources of one batch stored at once.
const SOURCE_PUTS: usize = 8;

/// What one account may do on these routes. Every account has the same, until the limits move to
/// the database (`account_limits`), where they can be raised for one account.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Check requests a minute (`POST /api/v1/checks`, the MCP tool). Reads do not count.
    pub checks_per_minute: u32,
    /// Export uploads a minute.
    pub uploads_per_minute: u32,
    /// Reads a minute: a check, the list, events, an upload's summary.
    pub reads_per_minute: u32,
    /// Bytes of exports uploaded in the last day.
    pub upload_bytes_per_day: u64,
    /// Requests with a token QED does not know, per address a minute. A known token is not
    /// counted against its address.
    pub auth_failures_per_minute: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            checks_per_minute: 600,
            uploads_per_minute: 600,
            reads_per_minute: 3000,
            upload_bytes_per_day: 1 << 30,
            auth_failures_per_minute: 60,
        }
    }
}

fn per_minute(name: &'static str, limit: u32) -> Limit {
    Limit {
        name,
        limit,
        window: 60,
    }
}

/// What the site needs for checks: where they are on, and where exports and sources go.
pub struct Checks {
    /// The environments QED takes checks in (`QED_EXPORT_CHECKS`). None: off.
    pub serving: Serving,
    /// Where uploaded exports and sources go, by SHA-256. Checks stay off without it.
    pub store: Option<Arc<dyn BlobStore>>,
    /// Where an upload is written while it streams, before it goes to the store.
    pub staging: PathBuf,
    /// The process's upload slots ([`UPLOADS`]).
    pub uploads: Arc<Semaphore>,
    /// The accounts streaming an upload in this process, one each.
    pub uploading: Arc<Mutex<HashSet<Uuid>>>,
    /// [`UPLOAD_WAIT`] and [`UPLOAD_DEADLINE`]; tests shorten them.
    pub upload_wait: Duration,
    pub upload_deadline: Duration,
    pub limits: Limits,
}

impl Default for Checks {
    fn default() -> Self {
        Checks::off()
    }
}

impl Checks {
    /// Off: no environment.
    pub fn off() -> Checks {
        Checks {
            serving: Serving::default(),
            store: None,
            staging: std::env::temp_dir(),
            uploads: Arc::new(Semaphore::new(UPLOADS)),
            uploading: Arc::new(Mutex::new(HashSet::new())),
            upload_wait: UPLOAD_WAIT,
            upload_deadline: UPLOAD_DEADLINE,
            limits: Limits::default(),
        }
    }

    /// On in what `serving` names, storing in `store`.
    pub fn on(serving: Serving, store: Arc<dyn BlobStore>) -> Checks {
        Checks {
            serving,
            store: Some(store),
            ..Checks::off()
        }
    }

    /// Whether QED takes checks in `environment`.
    pub fn enabled(&self, environment: &str) -> bool {
        self.store.is_some() && self.serving.serves(environment)
    }

    /// Whether QED takes checks in any environment.
    pub fn any(&self) -> bool {
        self.store.is_some() && !self.serving.is_off()
    }
}

/// The answer for a check kind that is off.
pub fn off(environment: Option<&str>) -> ApiError {
    let refusal = kind::Refusal::off(environment.unwrap_or("any environment"));
    ApiError::new(
        StatusCode::FORBIDDEN,
        "export_checks_off",
        refusal.message,
        refusal.next_step,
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

/// Why the run kind made no check, as an API error.
fn not_created(e: CreateError) -> ApiError {
    match e {
        CreateError::Refused(r) => {
            let status = match r.code {
                kind::Code::ExportChecksOff => StatusCode::FORBIDDEN,
                kind::Code::EnvironmentDefect => StatusCode::SERVICE_UNAVAILABLE,
                kind::Code::KernelBudget => StatusCode::TOO_MANY_REQUESTS,
                _ => StatusCode::UNPROCESSABLE_ENTITY,
            };
            ApiError::new(status, r.code.as_str(), r.message, r.next_step)
        }
        CreateError::Invalid(message) => ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_check",
            message,
            "Check the request's fields against POST /api/v1/checks in /api/openapi.json.",
        ),
        CreateError::Database(e) => e.into(),
    }
}

/// Why the registry refused a check's imports, as an API error.
fn registry_refused(e: registry::IntakeError) -> ApiError {
    match e {
        registry::IntakeError::Database(e) => e.into(),
        e => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            e.code(),
            e.to_string(),
            e.next_step(),
        ),
    }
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
    // Only unknown tokens count against an address, so one address may send many accounts'
    // requests; each account's requests count against the account.
    let failures = per_minute(
        "check-auth-failures",
        state.checks.limits.auth_failures_per_minute,
    );
    let address = format!("check-auth:{ip}");
    let seen = state.limiter.peek(failures, &address);
    if !seen.allowed {
        return Err(ApiError::limited(
            &seen,
            "requests with an unknown token a minute",
        ));
    }
    match owner_of(&state.db, token).await? {
        Some(owner) => Ok(owner),
        None => {
            state.limiter.hit(failures, &address);
            Err(unauthenticated())
        }
    }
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
    let d = state.limiter.hit(limit, &format!("account:{owner}"));
    if d.allowed {
        Ok(())
    } else {
        let mut e = ApiError::limited(&d, what);
        e.message = format!(
            "This account has used its {} {what} for this window.",
            d.limit
        );
        Err(e)
    }
}

/// A read of this account's checks or uploads: off answers `export_checks_off`, and reads count
/// against the account's reads, not its check requests.
pub fn read(state: &AppState, owner: &Owner) -> Result<(), ApiError> {
    if !state.checks.any() {
        return Err(off(None));
    }
    let limit = per_minute("check-reads", state.checks.limits.reads_per_minute);
    per_account(state, limit, owner.id, "reads of checks")
}

/// One of the process's upload slots, and the account's one upload at a time, until dropped.
pub struct Slot {
    _permit: OwnedSemaphorePermit,
    _account: Uploading,
}

struct Uploading {
    set: Arc<Mutex<HashSet<Uuid>>>,
    owner: Uuid,
}

impl Drop for Uploading {
    fn drop(&mut self) {
        self.set
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.owner);
    }
}

fn uploads_busy(message: &str) -> ApiError {
    let mut e = ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        "uploads_busy",
        message,
        "Send the upload again in a few seconds.",
    );
    e.header("retry-after", "2".into());
    e
}

/// Take a slot for an upload of `owner`'s: at once if the account streams nothing else here, and
/// within [`UPLOAD_WAIT`] for one of the process's [`UPLOADS`].
pub async fn slot(st: &AppState, owner: Uuid) -> Result<Slot, ApiError> {
    let account = {
        let mut set = st
            .checks
            .uploading
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !set.insert(owner) {
            return Err(uploads_busy(
                "This account is sending another export to QED now; it sends one at a time.",
            ));
        }
        Uploading {
            set: st.checks.uploading.clone(),
            owner,
        }
    };
    let permit = tokio::time::timeout(
        st.checks.upload_wait,
        st.checks.uploads.clone().acquire_owned(),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or_else(|| uploads_busy("QED is reading as many exports as it can at once."))?;
    Ok(Slot {
        _permit: permit,
        _account: account,
    })
}

/// The bytes `owner` may still upload today. None left answers `upload_budget`.
async fn budget(st: &AppState, owner: Uuid, wanted: u64) -> Result<u64, ApiError> {
    let limit = st.checks.limits.upload_bytes_per_day;
    let used = db::uploaded_today(&st.db, owner).await?;
    let left = limit.saturating_sub(used);
    if left == 0 || wanted > left {
        return Err(over_budget(limit, used));
    }
    Ok(left)
}

fn over_budget(limit: u64, used: u64) -> ApiError {
    let mut e = ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        "upload_budget",
        format!(
            "This account uploaded {used} bytes of exports in the last day, and may upload {limit}."
        ),
        "Check the exports already uploaded (GET /api/v1/exports/{sha256} answers without a new upload), send more tomorrow, or ask QED to raise this account's budget.",
    );
    e.header("retry-after", "3600".into());
    e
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
    read(&st, &owner)?;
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
    uploads(&st, owner.id)?;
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
    let left = budget(&st, owner.id, declared.unwrap_or(0)).await?;
    let _slot = slot(&st, owner.id).await?;
    let deadline = st.checks.upload_deadline;
    let (summary, file) = tokio::time::timeout(
        deadline,
        receive(&st.checks.staging, request, left),
    )
    .await
    .map_err(|_| {
        ApiError::new(
            StatusCode::REQUEST_TIMEOUT,
            "upload_timeout",
            format!("The upload took longer than {} s.", deadline.as_secs()),
            "Send the export again from a faster connection; 16 MiB must arrive within the time.",
        )
    })??;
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

/// The most bytes of an export the MCP tool takes inline; larger ones are uploaded with
/// `PUT /api/v1/exports/{sha256}`. JSON escaping keeps it within MCP's 2 MiB request.
pub const MCP_EXPORT_BYTES: usize = 1 << 20;

/// Take an export sent inline (the MCP tool): the same scan, store and record as an upload.
pub async fn upload_inline(
    st: &AppState,
    owner: &Owner,
    environment: &str,
    export: &str,
) -> Result<ExportSummary, ApiError> {
    gate(st, owner, environment)?;
    uploads(st, owner.id)?;
    if export.len() > MCP_EXPORT_BYTES {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "export_too_large",
            format!(
                "The export is {} bytes; this tool takes at most {MCP_EXPORT_BYTES} inline.",
                export.len()
            ),
            "Upload it with PUT /api/v1/exports/{sha256} (qed push --check does), then call check_export with export_sha256.",
        ));
    }
    let sha256 = qed_core::sha256_hex(export.as_bytes());
    if let Some(summary) = db::export(&st.db, owner.id, &sha256).await? {
        return Ok(summary);
    }
    budget(st, owner.id, export.len() as u64).await?;
    // The same slot as an upload: the scan parses a line at a time, and one at once per account.
    let _slot = slot(st, owner.id).await?;
    let mut scanner = Scanner::new();
    scanner.feed(export.as_bytes()).map_err(refused)?;
    let summary = scanner.finish().map_err(refused)?;
    let Some(store) = st.checks.store.as_ref() else {
        return Err(off(None));
    };
    store.put(export.as_bytes().to_vec()).await.map_err(|e| {
        tracing::error!(error = %e, "storing an inline export failed");
        ApiError::unavailable(
            "QED could not store the export.",
            "Send it again in a minute.",
        )
    })?;
    db::record_export(&st.db, owner.id, &summary).await?;
    Ok(summary)
}

/// The account's check `id`, with where to read it.
pub async fn check_reply(st: &AppState, owner: &Owner, id: Uuid) -> Result<CheckReply, ApiError> {
    read(st, owner)?;
    let check = db::get(&st.db, owner.id, id).await?.ok_or_else(missing)?;
    Ok(reply(check))
}

/// Export uploads count against the account's uploads a minute.
fn uploads(st: &AppState, owner: Uuid) -> Result<(), ApiError> {
    let limit = per_minute("export-uploads", st.checks.limits.uploads_per_minute);
    per_account(st, limit, owner, "export uploads")
}

/// Read an upload into a staging file through the scanner, which refuses it at the first limit,
/// and at `budget` bytes, what the account may still upload today.
async fn receive(
    staging: &std::path::Path,
    request: Request,
    budget: u64,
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
    let mut read = 0u64;
    loop {
        let next = tokio::time::timeout(UPLOAD_IDLE, body.next())
            .await
            .map_err(|_| {
                ApiError::new(
                    StatusCode::REQUEST_TIMEOUT,
                    "upload_timeout",
                    format!("The upload sent nothing for {} s.", UPLOAD_IDLE.as_secs()),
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
        read += chunk.len() as u64;
        if read > budget {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "upload_budget",
                format!(
                    "The export is larger than the {budget} bytes this account may still upload today."
                ),
                "Send it tomorrow, or ask QED to raise this account's budget.",
            ));
        }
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
    owns(st, owner.id, &request.fields.namespace).await?;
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

/// A check binds names in a namespace of its own account's (ADR 0056, decision 6): the namespace's
/// first part is the account's name, and no other account holds the namespace.
async fn owns(st: &AppState, owner: Uuid, namespace: &str) -> Result<(), ApiError> {
    match db::namespace(&st.db, owner, namespace).await? {
        db::Namespace::Owned => Ok(()),
        db::Namespace::NotOwned => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "namespace_not_owned",
            format!("The namespace {namespace} belongs to another account."),
            "Use a namespace whose first part is this account's name, such as <your name>/pr-1.",
        )),
        db::Namespace::Invalid(why) => Err(refused(Refusal {
            code: "invalid_check",
            message: format!("namespace: {why}."),
            next: "Send a namespace such as <your name>/pr-1.".into(),
        })),
    }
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
/// export with their closure stays within decision 1's limits, from the sizes each module
/// recorded (`db::registry_entries::closure`, Work 5).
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
    rules::check_closure(export, rules::Closure::default()).map_err(refused)?;
    if request.fields.imports.is_empty() {
        return Ok(());
    }
    let hashes: Vec<String> = request.fields.imports.values().cloned().collect();
    let sizes = Sizes {
        bytes: export.bytes,
        lines: export.lines,
        declarations: export.declarations,
        modules: 0,
    };
    let scope = Scope::of(request.fields.visibility.as_str(), owner);
    registry::closure(
        &st.db,
        scope,
        &hashes,
        sizes,
        &closure_rules::Limits::INITIAL,
    )
    .await
    .map_err(registry_refused)?;
    Ok(())
}

/// A check's source as the check records it: its SHA-256 and size. The bytes are stored once the
/// check is made ([`store_source`]), so a refused request stores nothing.
fn source_of(source: &str) -> Stored {
    Stored {
        sha256: qed_core::sha256_hex(source.as_bytes()),
        bytes: source.len() as u64,
    }
}

/// Store a check's source, for display, after its check was made. No step compiles or reads it,
/// so a failure is logged and the check stands.
async fn store_source(st: &AppState, check: Uuid, source: &str) {
    let Some(store) = st.checks.store.as_ref() else {
        return;
    };
    if let Err(e) = store.put(source.as_bytes().to_vec()).await {
        tracing::error!(%check, error = %e, "storing a check's source failed");
    }
}

/// Check everything intake checks, make the check and store its source. Returns the check.
pub async fn submit(
    st: &AppState,
    owner: &Owner,
    request: &CheckRequest,
    via: Via,
) -> Result<CheckReply, ApiError> {
    let limit = per_minute("check-requests", st.checks.limits.checks_per_minute);
    per_account(st, limit, owner.id, "check requests")?;
    let export = admissible(st, owner, request).await?;
    let made = db::request(
        owner.id,
        request,
        &export,
        source_of(&request.fields.source),
        via,
    );
    let created = runs::create(&st.db, &st.checks.serving, &made)
        .await
        .map_err(not_created)?;
    store_source(st, created.id(), &request.fields.source).await;
    let check = db::get(&st.db, owner.id, created.id())
        .await?
        .ok_or_else(missing)?;
    Ok(reply(check))
}

/// Make the checks of a batch's pending check items, after the batch was recorded or sent again.
/// Each item is claimed first, so two sends of one request make one check per item. Checks are
/// made one at a time, on one connection; the sources of those made are then stored a few at a
/// time. A refusal of the run kind (`environment_defect`, `kernel_budget`) is the item's answer.
pub async fn make_batch_checks(st: &AppState, owner: Uuid, batch: Uuid) -> Result<(), ApiError> {
    let claimed = db::claim(&st.db, owner, batch).await?;
    let mut made: Vec<(Uuid, String)> = Vec::new();
    for item in claimed {
        let Some(export) = db::export(&st.db, owner, &item.request.export_sha256).await? else {
            db::settle(
                &st.db,
                batch,
                item.ordinal,
                Err((
                    "export_not_uploaded",
                    "This client uploaded no export with this SHA-256.",
                    "Upload it with PUT /api/v1/exports/{sha256}, then send a new batch.",
                )),
            )
            .await?;
            continue;
        };
        let source = source_of(&item.request.fields.source);
        let request = db::request(owner, &item.request, &export, source, Via::Batch);
        match runs::create(&st.db, &st.checks.serving, &request).await {
            Ok(created) => {
                db::settle(&st.db, batch, item.ordinal, Ok(created.id())).await?;
                made.push((created.id(), item.request.fields.source));
            }
            Err(CreateError::Refused(r)) => {
                db::settle(
                    &st.db,
                    batch,
                    item.ordinal,
                    Err((r.code.as_str(), &r.message, &r.next_step)),
                )
                .await?
            }
            Err(CreateError::Invalid(m)) => {
                db::settle(
                    &st.db,
                    batch,
                    item.ordinal,
                    Err((
                        "invalid_check",
                        &m,
                        "Fix the item and send it in a new batch.",
                    )),
                )
                .await?
            }
            Err(CreateError::Database(e)) => return Err(e.into()),
        }
    }
    futures::stream::iter(made)
        .for_each_concurrent(SOURCE_PUTS, |(check, source)| async move {
            store_source(st, check, &source).await;
        })
        .await;
    Ok(())
}

fn missing() -> ApiError {
    ApiError::not_found(
        "QED could not find this check.",
        "Read a check this account made: GET /api/v1/checks lists them.",
    )
}

/// The longest `Idempotency-Key` QED keeps.
pub const MAX_KEY_BYTES: usize = 128;

/// `POST /api/v1/checks`. With an `Idempotency-Key`, the same request sent again answers the check
/// the key made (200) and makes none.
pub async fn post(
    State(st): State<Shared>,
    owner: Owner,
    headers: HeaderMap,
    body: Result<Json<CheckRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(request) = body.map_err(body_error)?;
    let via = if headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ua| ua.starts_with("qed-cli/"))
    {
        Via::Cli
    } else {
        Via::Rest
    };
    let Some(key) = idempotency_key(&headers)? else {
        let reply = submit(&st, &owner, &request, via).await?;
        return Ok(made(StatusCode::ACCEPTED, reply));
    };
    if !st.checks.enabled(&request.environment) {
        return Err(off(Some(&request.environment)));
    }
    let digest = qed_core::sha256_hex(&serde_json::to_vec(&request).unwrap_or_default());
    match db::keyed(&st.db, owner.id, key, &digest).await? {
        db::Keyed::Make => match submit(&st, &owner, &request, via).await {
            Ok(reply) => {
                db::keyed_made(&st.db, owner.id, key, reply.check.id).await?;
                Ok(made(StatusCode::ACCEPTED, reply))
            }
            Err(e) => {
                db::keyed_failed(&st.db, owner.id, key).await?;
                Err(e)
            }
        },
        db::Keyed::Made(id) => Ok(made(StatusCode::OK, check_reply(&st, &owner, id).await?)),
        db::Keyed::InProgress => {
            let mut e = ApiError::new(
                StatusCode::CONFLICT,
                "check_in_progress",
                "A request with this Idempotency-Key is making its check now.",
                "Send the same request again in a second; it answers the check it made.",
            );
            e.header("retry-after", "1".into());
            Err(e)
        }
        db::Keyed::Conflict => Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "idempotency_key_reused",
            "This Idempotency-Key was sent with another request.",
            "Use a new key for each new check request.",
        )),
    }
}

/// The request's `Idempotency-Key`: 1 to 128 visible ASCII characters.
fn idempotency_key(headers: &HeaderMap) -> Result<Option<&str>, ApiError> {
    let Some(value) = headers.get("idempotency-key") else {
        return Ok(None);
    };
    match value.to_str() {
        Ok(k)
            if !k.is_empty()
                && k.len() <= MAX_KEY_BYTES
                && k.bytes().all(|b| b.is_ascii_graphic()) =>
        {
            Ok(Some(k))
        }
        _ => Err(ApiError::bad_request(
            format!("Idempotency-Key must be 1 to {MAX_KEY_BYTES} visible ASCII characters."),
            "Send a key such as a UUID, one for each new check request.",
        )),
    }
}

fn made(status: StatusCode, reply: CheckReply) -> Response {
    let location = HeaderValue::from_str(&reply.status_url).ok();
    let mut response = no_store(status, reply);
    if let Some(location) = location {
        response.headers_mut().insert(header::LOCATION, location);
    }
    response
}

/// `GET /api/v1/checks/{id}`.
pub async fn get(
    State(st): State<Shared>,
    owner: Owner,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    Ok(no_store(
        StatusCode::OK,
        check_reply(&st, &owner, id).await?,
    ))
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
    read(&st, &owner)?;
    if let Some(state) = &q.state
        && !matches!(state.as_str(), "queued" | "started" | "ended")
    {
        return Err(ApiError::bad_request(
            format!("state {state} is not a check's state."),
            "Use queued, started or ended, or leave it out.",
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
    read(&st, &owner)?;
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
