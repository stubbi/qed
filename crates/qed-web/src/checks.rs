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

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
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
use qed_core::db::export_checks::{CreateError, Created};
use qed_core::db::registry_entries as registry;
use qed_core::export_check::{self as kind, Accounts, Serving, Stored, Via, Visibility};
use qed_core::registry_entries::{self as closure_rules, Scope, Sizes};
use qed_source::check::{
    self as rules, CheckRequest, ExportSummary, MAX_EXPORT_BYTES, Refusal, Scanner,
};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;
use uuid::Uuid;

use crate::api::{ApiError, ApiQuery};
use crate::native::{body_error, no_store};
use crate::ratelimit::Limit;
use crate::state::{AppState, Shared};
use qed_core::db::account_limits::{Limit as AccountLimit, Limits as AccountLimits};

/// Uploads one process streams at once, unless `QED_EXPORT_UPLOADS` says otherwise. Each holds at
/// most one line of the export (1 MiB) and its parsed values (`MAX_LINE_VALUES`, a few MiB), the
/// depth of each expression (4 bytes each), and what the blob store needs to send it, at most the
/// export (16 MiB): two keep the site's 256 MiB well clear. Raise it only with the pod's memory.
/// Each account streams as many at once as its `export_uploads_at_once` allows (1 by default),
/// and never all of a process's: at most one less than the process's slots ([`at_once`]).
pub const UPLOADS: usize = 2;
/// How long a stopping process waits for the checks it is making and recording
/// ([`Checks::tasks`]) once its requests are answered.
pub const TASKS_GRACE: Duration = Duration::from_secs(10);
/// How often the site tries to release a key when no check was made.
const RECORD_ATTEMPTS: u32 = 4;
/// How long a whole upload may take: 16 MiB at 140 KB a second. Well under the proxy's 600 s, so
/// a slow sender frees its slot.
pub const UPLOAD_DEADLINE: Duration = Duration::from_secs(120);
/// How long an upload waits for one of its account's slots and one of the process's before it is
/// told to come back.
pub const UPLOAD_WAIT: Duration = Duration::from_secs(5);
/// The slowest upload QED keeps reading: at least [`Floor::bytes`] in every [`Floor::window`], so a
/// slow sender loses its slot within seconds. 256 KiB in 5 s; the last, shorter window of an
/// upload needs nothing.
pub const UPLOAD_FLOOR: Floor = Floor {
    window: Duration::from_secs(5),
    bytes: 256 << 10,
};
/// The body of `POST /api/v1/checks`: the source (256 KiB) as JSON escapes it, and the rest.
pub const MAX_REQUEST_BYTES: usize = 2 << 20;
/// Keep at least twelve of the site's sixteen database connections free of source writes.
/// Take the slot before borrowing a connection, including for non-keyed and MCP checks.
const SOURCE_PUTS: usize = 4;

/// The least an upload must send in each window of its time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Floor {
    pub window: Duration,
    pub bytes: u64,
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
    /// The process's upload slots: [`UPLOADS`], or `QED_EXPORT_UPLOADS`
    /// ([`Checks::set_upload_slots`]).
    pub uploads: Arc<Semaphore>,
    pub upload_slots: usize,
    source_slots: Arc<Semaphore>,
    /// The uploads this process reads, by account.
    pub uploading: Arc<Uploads>,
    /// [`UPLOAD_WAIT`], [`UPLOAD_DEADLINE`] and [`UPLOAD_FLOOR`]; tests change them.
    pub upload_wait: Duration,
    pub upload_deadline: Duration,
    pub upload_floor: Floor,
    /// Tests only. Pause after committing the check and its key or batch item, before replying.
    pub pause_after_create: Option<Arc<Pause>>,
    /// The tasks that make and record checks, which a stopping process waits for.
    pub tasks: Arc<Tasks>,
}

/// Tasks that must finish once started: each makes a check and records it. A stopping process
/// waits for them ([`Tasks::wait`]), and a batch stops between its items ([`Tasks::stopping`]).
#[derive(Default)]
pub struct Tasks {
    running: AtomicU64,
    stopping: std::sync::atomic::AtomicBool,
    ended: Notify,
}

struct Running(Arc<Tasks>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, Ordering::AcqRel);
        self.0.ended.notify_waiters();
    }
}

impl Tasks {
    /// Run `task` on its own, counted until it ends.
    pub fn spawn<F>(self: &Arc<Self>, task: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.running.fetch_add(1, Ordering::AcqRel);
        let running = Running(self.clone());
        tokio::spawn(async move {
            let _running = running;
            task.await
        })
    }

    /// Whether the process is stopping: a batch makes no further item.
    pub fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    /// Stop, and wait up to `grace` for the tasks running to end. True if none is left.
    pub async fn wait(&self, grace: Duration) -> bool {
        self.stopping
            .store(true, std::sync::atomic::Ordering::Release);
        let give_up = Instant::now() + grace;
        loop {
            let ended = self.ended.notified();
            tokio::pin!(ended);
            ended.as_mut().enable();
            if self.running.load(Ordering::Acquire) == 0 {
                return true;
            }
            if tokio::time::timeout_at(give_up, ended).await.is_err() {
                return self.running.load(Ordering::Acquire) == 0;
            }
        }
    }
}

/// Retry a fenced write up to [`RECORD_ATTEMPTS`] times, a little longer apart each time.
async fn record<F, Fut>(what: &str, mut write: F) -> Result<(), sqlx::Error>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<(), sqlx::Error>>,
{
    let mut pause = Duration::from_millis(100);
    let mut attempt = 1;
    loop {
        match write().await {
            Ok(()) => return Ok(()),
            Err(e) if attempt >= RECORD_ATTEMPTS => {
                tracing::error!(what, error = %e, "writing a check request failed");
                return Err(e);
            }
            Err(e) => {
                tracing::warn!(what, attempt, error = %e, "writing a check request failed; trying again");
                tokio::time::sleep(pause).await;
                pause *= 3;
                attempt += 1;
            }
        }
    }
}

/// A point a test holds the intake at: `reached` each time it gets there, then it waits for a
/// permit of `release`.
pub struct Pause {
    pub reached: Notify,
    pub release: Semaphore,
}

impl Default for Pause {
    fn default() -> Pause {
        Pause {
            reached: Notify::new(),
            release: Semaphore::new(0),
        }
    }
}

async fn pause(st: &AppState) {
    if let Some(p) = &st.checks.pause_after_create {
        p.reached.notify_one();
        if let Ok(permit) = p.release.acquire().await {
            permit.forget();
        }
    }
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
            upload_slots: UPLOADS,
            source_slots: Arc::new(Semaphore::new(SOURCE_PUTS)),
            uploading: Arc::new(Uploads::default()),
            upload_wait: UPLOAD_WAIT,
            upload_deadline: UPLOAD_DEADLINE,
            upload_floor: UPLOAD_FLOOR,
            pause_after_create: None,
            tasks: Arc::new(Tasks::default()),
        }
    }

    /// Stream at most `slots` uploads at once in this process (`QED_EXPORT_UPLOADS`), at least 1.
    pub fn set_upload_slots(&mut self, slots: usize) {
        let slots = slots.max(1);
        self.uploads = Arc::new(Semaphore::new(slots));
        self.upload_slots = slots;
    }

    /// On in what `serving` names, storing in `store`.
    pub fn on(serving: Serving, store: Arc<dyn BlobStore>) -> Checks {
        Checks {
            serving,
            store: Some(store),
            ..Checks::off()
        }
    }

    /// Refuse overload before cloning source bytes or queuing tasks behind slow writes.
    fn reserve_source(&self) -> Result<OwnedSemaphorePermit, CreateError> {
        self.source_slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| CreateError::SourceUnavailable)
    }

    /// Whether QED takes checks in `environment`.
    pub fn enabled(&self, environment: &str) -> bool {
        self.store.is_some() && self.serving.serves(environment)
    }

    /// Only advertise environments open to ordinary accounts.
    pub fn advertised(&self) -> bool {
        self.any()
            && self
                .serving
                .environments()
                .any(|env| !self.serving.private_trial(env))
    }

    /// What every account may send, in words, for the texts that name the check tools.
    pub fn accepts(&self) -> Option<String> {
        self.serving.accounts().map(|a| {
            format!(
                "In v4.33.1-fc-9097e2f9 every account can check standalone Lean 4.33.1 modules that {}, with {}. Each check is fresh and private. Use no target, statements or registry imports.",
                a.imports_text(),
                a.sizes_text()
            )
        })
    }

    /// Whether accounts may send exports that the MCP tool does not take inline.
    pub fn over_inline(&self) -> bool {
        self.serving
            .accounts()
            .is_some_and(|a| a.export_bytes() > MCP_EXPORT_BYTES as u64)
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
        CreateError::UploadBudget { limit, used } => over_budget(limit, used),
        CreateError::SourceUnavailable => {
            let mut error = ApiError::unavailable(
                "QED could not store the check's source.",
                "Send the same request again in a second.",
            );
            error.header("retry-after", "1".into());
            error
        }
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
    // As for drafts (`native::authenticate`): authentications count against the address, unknown
    // tokens and accounts not raised past the default API limit alike; a raised account counts
    // against its own limits alone. A token found to be no one's a moment ago was counted then.
    if state.callers.refused(token) {
        return Err(unauthenticated());
    }
    if !crate::account_limits::failures_allowed(&state.limiter, ip) {
        return Err(ApiError::limited(
            &crate::account_limits::failures_decision(&state.limiter, ip),
            "authentication requests a minute",
        ));
    }
    let Some(owner) = owner_of(&state.db, token).await? else {
        crate::account_limits::count_failure(&state.limiter, ip);
        return Err(unauthenticated());
    };
    if crate::account_limits::counts_per_address(
        state,
        owner.id,
        qed_core::db::account_limits::Limit::ApiRequestsPerMinute,
    )
    .await
    {
        crate::account_limits::count_failure(&state.limiter, ip);
    }
    Ok(owner)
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

/// The account's limits (`account_limits`): the same for every account until QED's owner raises
/// one account's.
async fn limits_of(state: &AppState, owner: Uuid) -> AccountLimits {
    qed_core::db::account_limits::effective_or_default(&state.db, owner).await
}

fn account_checks_scope(accounts: Accounts) -> ApiError {
    ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "unsupported_export",
        format!(
            "Direct verification accepts standalone Lean 4.33.1 modules that {}, with {}.",
            accounts.imports_text(),
            accounts.sizes_text()
        ),
        "Change the module's imports or split it, then export it again. Leave out targets, statements and registry imports. Use source submission for other modules.",
    )
}

/// Count one check request of `owner` against its check requests a minute. Reads and uploads count
/// against the account's API requests a minute instead (`api::read_limits`), so polling a check
/// never uses up the requests that make checks.
async fn check_request(state: &AppState, owner: Uuid) -> Result<(), ApiError> {
    let limits = limits_of(state, owner).await;
    let limit = per_minute(
        "check-requests",
        limits.per_window(AccountLimit::CheckRequestsPerMinute),
    );
    let d = state.limiter.hit(limit, &owner.to_string());
    if d.allowed {
        Ok(())
    } else {
        Err(ApiError::account_limited(&d, "check requests a minute"))
    }
}

/// A read of this account's checks or uploads: off answers `export_checks_off`.
pub fn read(state: &AppState) -> Result<(), ApiError> {
    if state.checks.any() {
        Ok(())
    } else {
        Err(off(None))
    }
}

/// The uploads a process reads: whose, since when, how long each said it is and how much of it
/// came, so that a busy answer can say when a slot is likely to free.
#[derive(Default)]
pub struct Uploads {
    table: Mutex<HashMap<u64, Upload>>,
    next: AtomicU64,
    freed: Notify,
}

struct Upload {
    owner: Uuid,
    started: Instant,
    declared: Option<u64>,
    read: Arc<AtomicU64>,
}

impl Uploads {
    fn table(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Upload>> {
        self.table.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// When an upload that `read` of `declared` bytes in `elapsed` is likely to end: at the rate it
/// has kept, and at its `deadline` at the latest, or then when it said no length.
pub fn ends_in(
    elapsed: Duration,
    declared: Option<u64>,
    read: u64,
    deadline: Duration,
) -> Duration {
    let latest = deadline.saturating_sub(elapsed);
    match declared {
        Some(total) if read > 0 && total >= read => {
            let projected = elapsed.mul_f64(total as f64 / read as f64);
            projected.saturating_sub(elapsed).min(latest)
        }
        _ => latest,
    }
}

/// The seconds until the first of `uploads` likely ends, at least 1: the `Retry-After` of a busy
/// answer.
fn retry_after<'a>(
    uploads: impl Iterator<Item = &'a Upload>,
    deadline: Duration,
    now: Instant,
) -> u64 {
    uploads
        .map(|u| {
            ends_in(
                now.saturating_duration_since(u.started),
                u.declared,
                u.read.load(Ordering::Relaxed),
                deadline,
            )
        })
        .min()
        .map_or(1, |d| d.as_secs_f64().ceil() as u64)
        .max(1)
}

/// How many uploads an account whose `export_uploads_at_once` is `limit` streams at once in a
/// process of `slots`: never all of them, so one account cannot fill a process; at least 1.
pub fn at_once(limit: usize, slots: usize) -> usize {
    limit.min(slots.saturating_sub(1)).max(1)
}

/// One of the account's upload slots and one of the process's, until dropped.
pub struct Slot {
    _permit: OwnedSemaphorePermit,
    entry: Entry,
}

impl Slot {
    /// The count of bytes read, which a busy answer reads to say when this upload ends.
    fn progress(&self) -> &AtomicU64 {
        &self.entry.read
    }
}

struct Entry {
    uploads: Arc<Uploads>,
    id: u64,
    read: Arc<AtomicU64>,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.uploads.table().remove(&self.id);
        self.uploads.freed.notify_waiters();
    }
}

fn uploads_busy(message: String, retry: u64) -> ApiError {
    let mut e = ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        "uploads_busy",
        message,
        "Send the upload again after Retry-After seconds.",
    );
    e.header("retry-after", retry.to_string());
    e
}

/// Take a slot for an upload of `owner`'s that says it is `declared` bytes long: one of the
/// account's `export_uploads_at_once` in this process (1 by default) and one of the process's
/// [`UPLOADS`], waiting up to [`UPLOAD_WAIT`] for both. Busy answers say when a slot likely frees.
pub async fn slot(st: &AppState, owner: Uuid, declared: Option<u64>) -> Result<Slot, ApiError> {
    let at_once = at_once(
        db::uploads_at_once(&st.db, owner).await?,
        st.checks.upload_slots,
    );
    let uploads = &st.checks.uploading;
    let deadline = st.checks.upload_deadline;
    let give_up = Instant::now() + st.checks.upload_wait;
    let entry = loop {
        let freed = uploads.freed.notified();
        tokio::pin!(freed);
        freed.as_mut().enable();
        let retry = {
            let mut table = uploads.table();
            if table.values().filter(|u| u.owner == owner).count() < at_once {
                let id = uploads.next.fetch_add(1, Ordering::Relaxed);
                let read = Arc::new(AtomicU64::new(0));
                table.insert(
                    id,
                    Upload {
                        owner,
                        started: Instant::now(),
                        declared,
                        read: read.clone(),
                    },
                );
                break Entry {
                    uploads: uploads.clone(),
                    id,
                    read,
                };
            }
            retry_after(
                table.values().filter(|u| u.owner == owner),
                deadline,
                Instant::now(),
            )
        };
        if tokio::time::timeout_at(give_up, freed).await.is_err() {
            return Err(uploads_busy(
                format!(
                    "This account is sending {at_once} export{} to QED now, as many as it may at once.",
                    if at_once == 1 { "" } else { "s" }
                ),
                retry,
            ));
        }
    };
    let permit =
        match tokio::time::timeout_at(give_up, st.checks.uploads.clone().acquire_owned()).await {
            Ok(Ok(permit)) => permit,
            _ => {
                let retry = {
                    let table = uploads.table();
                    retry_after(
                        table
                            .values()
                            .filter(|u| !Arc::ptr_eq(&u.read, &entry.read)),
                        deadline,
                        Instant::now(),
                    )
                };
                return Err(uploads_busy(
                    "QED is reading as many exports as it can at once.".into(),
                    retry,
                ));
            }
        };
    Ok(Slot {
        _permit: permit,
        entry,
    })
}

/// The bytes `owner` may still upload today (`upload_bytes_per_day`). None left answers
/// `upload_budget`.
///
/// Nothing is reserved: uploads of one account that start at once each read against what was left
/// when it started. So an account can pass its budget by at most what its uploads in flight hold:
/// one less than its uploads at once per process ([`at_once`]) times the site's pods times 16 MiB
/// (16 MiB on the 3 pods of today at the default of 1). Check sources are counted under the
/// account lock. The next upload of the day then answers `upload_budget`.
async fn budget(st: &AppState, owner: Uuid, wanted: u64) -> Result<u64, ApiError> {
    let limit = limits_of(st, owner)
        .await
        .get(AccountLimit::UploadBytesPerDay)
        .max(0) as u64;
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
    read(&st)?;
    if owner.readable(&st).is_empty() {
        return Err(off(None));
    }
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
    if !st.checks.any() || owner.readable(&st).is_empty() {
        return Err(off(None));
    }
    sha_param(&sha256)?;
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
    if let Some(accounts) = st.checks.serving.accounts() {
        if declared.is_none_or(|n| n > accounts.export_bytes()) {
            return Err(account_checks_scope(accounts));
        }
        let decision = st
            .limiter
            .hit(per_minute("direct-uploads", 12), &owner.id.to_string());
        if !decision.allowed {
            return Err(ApiError::account_limited(
                &decision,
                "direct uploads a minute",
            ));
        }
    }
    let left = budget(&st, owner.id, declared.unwrap_or(0)).await?;
    let slot = slot(&st, owner.id, declared).await?;
    // Every upload that records no export for the sender's doing is charged, so holding a slot is
    // never free: one stopped at its declared length, one read and refused at the bytes read. One
    // QED failed to stage, store or record charges nothing.
    match take(&st, owner.id, &sha256, request, left, &slot).await {
        Ok(response) => Ok(response),
        Err(Failed::Ours(e)) => Err(e),
        Err(Failed::Stopped(e, reason)) => {
            charge(&st, owner.id, declared.unwrap_or(MAX_EXPORT_BYTES), reason).await;
            Err(e)
        }
        Err(Failed::Refused(e)) => {
            let read = slot.progress().load(Ordering::Relaxed);
            if read > 0 {
                charge(&st, owner.id, read, "upload_refused").await;
            }
            Err(e)
        }
    }
}

/// Read, scan, store and record an upload of `owner`'s in its `slot`.
async fn take(
    st: &AppState,
    owner: Uuid,
    sha256: &str,
    request: Request,
    left: u64,
    slot: &Slot,
) -> Result<Response, Failed> {
    let deadline = st.checks.upload_deadline;
    let received = tokio::time::timeout(
        deadline,
        receive(
            &st.checks.staging,
            request,
            left,
            st.checks.upload_floor,
            slot.progress(),
        ),
    )
    .await;
    let (summary, file) = match received {
        Ok(received) => received?,
        Err(_) => {
            return Err(Failed::Stopped(
                ApiError::new(
                    StatusCode::REQUEST_TIMEOUT,
                    "upload_timeout",
                    format!("The upload took longer than {} s.", deadline.as_secs()),
                    "Send the export again from a faster connection; 16 MiB must arrive within the time. The upload counted against this account's bytes a day.",
                ),
                "upload_timeout",
            ));
        }
    };
    if let Some(accounts) = st.checks.serving.accounts()
        && !accounts.takes_export(summary.bytes, summary.declarations, &summary.imports)
    {
        return Err(Failed::Refused(account_checks_scope(accounts)));
    }
    if summary.sha256 != sha256 {
        return Err(Failed::Refused(ApiError::bad_request(
            format!(
                "The export's bytes hash to {}, not to the SHA-256 in the address.",
                summary.sha256
            ),
            "Send the file unchanged to PUT /api/v1/exports/{its SHA-256}.",
        )));
    }
    let Some(store) = st.checks.store.as_ref() else {
        return Err(Failed::Ours(off(None)));
    };
    let stored = store.put_file_always(file.path()).await.map_err(|e| {
        tracing::error!(error = %e, "storing an uploaded export failed");
        Failed::Ours(ApiError::unavailable(
            "QED could not store the export.",
            "Send the upload again in a minute.",
        ))
    })?;
    if stored != summary.sha256 {
        tracing::error!(stored, scanned = %summary.sha256, "an export changed while it was stored");
        return Err(Failed::Ours(ApiError::unavailable(
            "QED could not store the export.",
            "Send the upload again in a minute.",
        )));
    }
    let created = db::record_export(&st.db, owner, &summary)
        .await
        .map_err(|e| Failed::Ours(ApiError::from(e)))?;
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
    if let Some(accounts) = st.checks.serving.accounts() {
        if export.len() as u64 > accounts.export_bytes() {
            return Err(account_checks_scope(accounts));
        }
        let decision = st
            .limiter
            .hit(per_minute("direct-uploads", 12), &owner.id.to_string());
        if !decision.allowed {
            return Err(ApiError::account_limited(
                &decision,
                "direct uploads a minute",
            ));
        }
    }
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
    let _slot = slot(st, owner.id, Some(export.len() as u64)).await?;
    let mut scanner = Scanner::new();
    scanner.feed(export.as_bytes()).map_err(refused)?;
    let summary = scanner.finish().map_err(refused)?;
    if let Some(accounts) = st.checks.serving.accounts()
        && !accounts.takes_export(summary.bytes, summary.declarations, &summary.imports)
    {
        return Err(account_checks_scope(accounts));
    }
    let Some(store) = st.checks.store.as_ref() else {
        return Err(off(None));
    };
    store
        .put_always(export.as_bytes().to_vec())
        .await
        .map_err(|e| {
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
    read(st)?;
    let check = db::get(&st.db, owner.id, id)
        .await?
        .filter(|c| {
            owner.granted(&c.environment)
                && st.checks.serving.admits_owner(&c.environment, owner.id)
                && st.checks.enabled(&c.environment)
        })
        .ok_or_else(missing)?;
    Ok(reply(check))
}

/// Only the owner can read a check's own seal, and only in a served, granted environment.
/// The public verification route remains restricted to public records.
pub async fn verification_reply(
    st: &AppState,
    owner: &Owner,
    id: Uuid,
) -> Result<db::evidence::Evidence, ApiError> {
    read(st)?;
    let environments = owner.readable(st);
    db::evidence::get(&st.db, owner.id, id, &environments)
        .await
        .map_err(|_| {
            tracing::error!(check = %id, "could not read or validate a private verification");
            ApiError::unavailable(
                "QED could not verify this record.",
                "Retry later. Do not rely on this check until its verification is available.",
            )
        })?
        .ok_or_else(|| {
            ApiError::not_found(
                "QED could not find a sealed verification for this check.",
                "Use the id of your own ended check. A reused answer has no seal of its own.",
            )
        })
}

/// Why an upload was not taken. The sender's doing is charged against the account's budget
/// ([`charge`]): refused for what it is (a limit of the scan, the budget, a SHA-256 other than its
/// address), or stopped for how it came, with the reason. QED's own failure is not.
enum Failed {
    Refused(ApiError),
    Stopped(ApiError, &'static str),
    Ours(ApiError),
}

/// Charge `owner` `bytes` for an upload that recorded no export, so holding a slot is never free.
async fn charge(st: &AppState, owner: Uuid, bytes: u64, reason: &str) {
    if let Err(e) = db::charge_upload(&st.db, owner, bytes, reason).await {
        tracing::error!(%owner, error = %e, "charging a stopped upload failed");
    }
}

/// Read an upload into a staging file through the scanner, which refuses it at the first limit,
/// and at `budget` bytes, what the account may still upload today. An upload that sends less than
/// `floor.bytes` in any `floor.window` is stopped, and `progress` counts the bytes read.
async fn receive(
    staging: &std::path::Path,
    request: Request,
    budget: u64,
    floor: Floor,
    progress: &AtomicU64,
) -> Result<(ExportSummary, tempfile::NamedTempFile), Failed> {
    let unavailable = |e: std::io::Error| {
        tracing::error!(error = %e, "staging an upload failed");
        Failed::Ours(ApiError::unavailable(
            "QED could not stage the upload.",
            "Send it again in a minute.",
        ))
    };
    let refused = |r: Refusal| Failed::Refused(refused(r));
    let staged = tempfile::Builder::new()
        .prefix("qed-export-")
        .tempfile_in(staging)
        .map_err(unavailable)?;
    let mut out = tokio::fs::File::from_std(staged.reopen().map_err(unavailable)?);
    let mut scanner = Scanner::new();
    let mut body = request.into_body().into_data_stream();
    let mut read = 0u64;
    let mut window_end = Instant::now() + floor.window;
    let mut in_window = 0u64;
    loop {
        while Instant::now() >= window_end {
            if in_window < floor.bytes {
                return Err(Failed::Stopped(
                    ApiError::new(
                        StatusCode::REQUEST_TIMEOUT,
                        "upload_too_slow",
                        format!(
                            "The upload sent {in_window} bytes in {} s; QED reads an upload that sends at least {} bytes every {} s.",
                            floor.window.as_secs_f64(),
                            floor.bytes,
                            floor.window.as_secs_f64()
                        ),
                        "Send the export again in one request from a faster connection. The upload counted against this account's bytes a day.",
                    ),
                    "upload_too_slow",
                ));
            }
            window_end += floor.window;
            in_window = 0;
        }
        let next = match tokio::time::timeout_at(window_end, body.next()).await {
            Ok(next) => next,
            Err(_) => continue,
        };
        let Some(chunk) = next else { break };
        let chunk = chunk.map_err(|e| {
            Failed::Stopped(
                ApiError::bad_request(
                    format!("The upload broke off: {e}."),
                    "Send the export again. The upload counted against this account's bytes a day.",
                ),
                "upload_broken",
            )
        })?;
        // Counted before the scan, so a chunk the scan refuses is charged too.
        read += chunk.len() as u64;
        in_window += chunk.len() as u64;
        progress.store(read, Ordering::Relaxed);
        scanner.feed(&chunk).map_err(refused)?;
        if read > budget {
            return Err(Failed::Refused(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "upload_budget",
                format!(
                    "The export is larger than the {budget} bytes this account may still upload today."
                ),
                "Send it tomorrow, or ask QED to raise this account's budget.",
            )));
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
}

pub fn reply(check: db::Check) -> CheckReply {
    CheckReply {
        status_url: format!("/api/v1/checks/{}", check.id),
        events_url: format!("/api/v1/checks/{}/events", check.id),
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
    request
        .validate_for_owner(kind::qualification_owner(owner.id, &request.environment))
        .map_err(refused)?;
    gate(st, owner, &request.environment)?;
    if st.checks.serving.private_trial(&request.environment)
        && (!request.fields.fresh || request.fields.visibility != rules::Visibility::Private)
    {
        return Err(off(Some(&request.environment)));
    }
    owns(st, owner.id, &request.fields.namespace).await?;
    let export = db::export(&st.db, owner.id, &request.export_sha256)
        .await?
        .ok_or_else(|| not_uploaded(&request.export_sha256))?;
    if let Some(accounts) = st.checks.serving.accounts()
        && (!accounts.takes_export(export.bytes, export.declarations, &export.imports)
            || request.fields.visibility != rules::Visibility::Private
            || !request.fields.imports.is_empty()
            || request.fields.target.is_some()
            || !request.fields.statements.is_empty()
            || request.fields.kernel_time != rules::KernelTime::Check
            || request.fields.source.len() > accounts.source_bytes())
    {
        return Err(account_checks_scope(accounts));
    }
    // The record and the reuse key name the module the export's header names, so the request may
    // not name another.
    if request.fields.module != export.module {
        return Err(refused(Refusal {
            code: "module_mismatch",
            message: format!(
                "module is {}, but the export's header names {}.",
                request.fields.module, export.module
            ),
            next:
                "Send the module the export was made of, as its header (meta.qed.module) names it."
                    .into(),
        }));
    }
    within_closure(st, owner.id, request, &export).await?;
    target_in_scope(st, owner.id, request).await?;
    Ok(export)
}

/// The same for every check item of a verification batch, before anything is recorded: one
/// refused item refuses the batch, its message naming the item.
pub async fn admissible_batch(
    st: &AppState,
    owner: Uuid,
    environments: Vec<String>,
    batch: &qed_source::verification::Batch,
) -> Result<(), ApiError> {
    let owner = Owner {
        id: owner,
        environments: Some(environments),
    };
    for item in &batch.items {
        let qed_source::verification::Input::Export(spec) = &item.input else {
            continue;
        };
        if let Some(accounts) = st.checks.serving.accounts() {
            return Err(account_checks_scope(accounts));
        }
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

impl Owner {
    fn readable(&self, st: &AppState) -> Vec<String> {
        st.checks
            .serving
            .environments()
            .filter(|env| self.granted(env) && st.checks.serving.admits_owner(env, self.id))
            .map(str::to_owned)
            .collect()
    }

    fn granted(&self, environment: &str) -> bool {
        self.environments
            .as_ref()
            .is_none_or(|e| e.iter().any(|e| e == environment))
    }
}

fn gate(st: &AppState, owner: &Owner, environment: &str) -> Result<(), ApiError> {
    if st.checks.enabled(environment)
        && owner.granted(environment)
        && st.checks.serving.admits_owner(environment, owner.id)
    {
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
    // Every check is private until ADR 0056's Work 9 (`export_checks::create` stores it so), so its
    // closure is read as a private one's: the account's own entries and every public one.
    let scope = Scope::of(Visibility::Private.as_str(), owner);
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

/// A pair's target entry is a statement entry the account may see, read in the scope its check is
/// made in, as its imports are: the account's own entries and every public one.
async fn target_in_scope(
    st: &AppState,
    owner: Uuid,
    request: &CheckRequest,
) -> Result<(), ApiError> {
    let Some(rules::Target::Entry(hash)) = &request.fields.target else {
        return Ok(());
    };
    let scope = Scope::of(Visibility::Private.as_str(), owner);
    match registry::find_entry(&st.db, scope, hash).await? {
        Some(entry) if entry.statement => Ok(()),
        Some(entry)
            if request.fields.visibility == rules::Visibility::Private
                && request.fields.fresh
                && request.fields.style.unwrap_or_default() == rules::Style::Statement
                && !request.fields.imports.is_empty()
                && entry.module.environment == request.environment
                && !entry.copy
                && entry.kind == closure_rules::EntryKind::Definition
                && entry.constants.len() == 1
                && kind::reduction_name(&entry.module.lean_module, &entry.constants[0].name)
                && kind::qualification_owner(owner, &request.environment) =>
        {
            Ok(())
        }
        Some(_) => Err(refused(Refusal {
            code: "target_not_statement",
            message: format!("The entry {hash} is no statement entry."),
            next: "Name a statement entry: a theorem of a challenge's statements.".into(),
        })),
        None => Err(refused(Refusal {
            code: "target_unknown",
            message: format!(
                "No statement entry {hash} that this account may see is in QED's registry."
            ),
            next:
                "Name the entry_sha256 of a statement entry, as its challenge's check answered it."
                    .into(),
        })),
    }
}

/// A check records the SHA-256 and size of the source stored before it commits.
fn source_of(source: &str) -> Stored {
    Stored {
        sha256: qed_core::sha256_hex(source.as_bytes()),
        bytes: source.len() as u64,
    }
}

async fn create(
    st: &AppState,
    request: &kind::Request,
    binding: Option<db::Binding<'_>>,
    text: &str,
    _slot: OwnedSemaphorePermit,
) -> Result<Option<Created>, CreateError> {
    let store = st
        .checks
        .store
        .as_deref()
        .ok_or(CreateError::SourceUnavailable)?;
    db::create(&st.db, &st.checks.serving, request, binding, text, store).await
}

/// Check everything intake checks, make the check and store its source. Returns the check.
pub async fn submit(
    st: &Shared,
    owner: &Owner,
    request: &CheckRequest,
    via: Via,
) -> Result<CheckReply, ApiError> {
    submit_keyed(st, owner, request, via, None).await
}

/// [`submit`] with `key`, the request's `Idempotency-Key`: the key records the check made, or is released when
/// none was. Once intake has passed, the check is made, recorded and its source stored in a task of
/// its own, so a client that goes away mid-request leaves no check unrecorded.
async fn submit_keyed(
    st: &Shared,
    owner: &Owner,
    request: &CheckRequest,
    via: Via,
    key: Option<db::KeyClaim>,
) -> Result<CheckReply, ApiError> {
    let (made, slot) = match intake(st, owner, request, via).await {
        Ok(made) => made,
        Err(e) => {
            release_key(st, owner.id, key.as_ref()).await;
            return Err(e);
        }
    };
    let task = {
        let (st, owner) = (st.clone(), owner.id);
        let source = request.fields.source.clone();
        st.checks.tasks.clone().spawn(async move {
            let binding = key.as_ref().map(db::Binding::Key);
            let created = match create(&st, &made, binding, &source, slot).await {
                Ok(Some(created)) => created,
                Ok(None) => return Err(in_progress()),
                Err(e) => {
                    release_key(&st, owner, key.as_ref()).await;
                    return Err(not_created(e));
                }
            };
            pause(&st).await;
            let check = db::get(&st.db, owner, created.id())
                .await?
                .ok_or_else(missing)?;
            Ok::<_, ApiError>(reply(check))
        })
    };
    task.await.map_err(|e| {
        tracing::error!(error = %e, "making a check failed");
        ApiError::unavailable(
            "QED could not make the check.",
            "Send it again in a minute.",
        )
    })?
}

async fn release_key(st: &AppState, owner: Uuid, key: Option<&db::KeyClaim>) {
    if let Some(key) = key {
        let _ = record("release idempotency key", || {
            db::keyed_failed(&st.db, owner, key)
        })
        .await;
    }
}

/// Check the request and reserve a source slot. The transaction enforces the daily budget.
async fn intake(
    st: &AppState,
    owner: &Owner,
    request: &CheckRequest,
    via: Via,
) -> Result<(kind::Request, OwnedSemaphorePermit), ApiError> {
    check_request(st, owner.id).await?;
    if let Some(accounts) = st.checks.serving.accounts() {
        if via == Via::Batch {
            return Err(account_checks_scope(accounts));
        }
        let account = st
            .limiter
            .hit(per_minute("direct-checks", 6), &owner.id.to_string());
        if !account.allowed {
            return Err(ApiError::account_limited(
                &account,
                "direct checks a minute",
            ));
        }
        let site = st.limiter.hit(per_minute("direct-site", 12), "all");
        if !site.allowed {
            return Err(ApiError::unavailable(
                "The verification service is busy.",
                "Retry in one minute.",
            ));
        }
    }
    let export = admissible(st, owner, request).await?;
    let source = source_of(&request.fields.source);
    let slot = st.checks.reserve_source().map_err(not_created)?;
    let mut made = db::request(owner.id, request, &export, source, via);
    if st.checks.serving.account_checks() {
        made.fresh = true;
    }
    Ok((made, slot))
}

/// Make the checks of a batch's pending check items, after the batch was recorded or sent again.
/// Each item is claimed first, so two sends of one request make one check per item. Checks are
/// made one at a time with their sources. A refusal of the run kind
/// (`environment_defect`, `kernel_budget`) is the item's answer,
/// and so is a source past the account's bytes a day. It runs in a task of its own, so a client
/// that goes away mid-request leaves no item made and unsettled.
pub async fn make_batch_checks(st: &Shared, owner: Uuid, batch: Uuid) -> Result<(), ApiError> {
    let task = st.clone();
    st.checks
        .tasks
        .spawn(async move { make_batch(&task, owner, batch).await })
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "making a batch's checks failed");
            ApiError::unavailable(
                "QED could not make the batch's checks.",
                "Send the same batch request again; it makes each check once.",
            )
        })?
}

async fn make_batch(st: &AppState, owner: Uuid, batch: Uuid) -> Result<(), ApiError> {
    let claimed = db::claim(&st.db, owner, batch).await?;
    for item in claimed {
        // A stopping process makes no further item; a resend makes the rest once their claim ends.
        if st.checks.tasks.stopping() {
            break;
        }
        let Some(export) = db::export(&st.db, owner, &item.request.export_sha256).await? else {
            db::refuse(
                &st.db,
                &item,
                "export_not_uploaded",
                "This client uploaded no export with this SHA-256.",
                "Upload it with PUT /api/v1/exports/{sha256}, then send a new batch.",
            )
            .await?;
            continue;
        };
        let source = source_of(&item.request.fields.source);
        let request = db::request(owner, &item.request, &export, source, Via::Batch);
        let binding = db::Binding::Item(&item);
        let created = match st.checks.reserve_source() {
            Ok(slot) => {
                create(
                    st,
                    &request,
                    Some(binding),
                    &item.request.fields.source,
                    slot,
                )
                .await
            }
            Err(e) => Err(e),
        };
        match created {
            Err(CreateError::UploadBudget { limit, used }) => {
                let e = over_budget(limit, used);
                db::refuse(&st.db, &item, "upload_budget", &e.message, &e.next).await?;
            }
            Ok(Some(_)) => pause(st).await,
            Ok(None) => continue,
            Err(CreateError::Refused(r)) => {
                db::refuse(&st.db, &item, r.code.as_str(), &r.message, &r.next_step).await?
            }
            Err(CreateError::Invalid(m)) => {
                db::refuse(
                    &st.db,
                    &item,
                    "invalid_check",
                    &m,
                    "Fix the item and send it in a new batch.",
                )
                .await?
            }
            Err(e @ (CreateError::Database(_) | CreateError::SourceUnavailable)) => {
                db::release_batch(&st.db, &item).await?;
                return Err(not_created(e));
            }
        }
    }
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
    // A grant can narrow between requests. Even the distinction between an identical
    // retry and a key conflict would disclose information about an inaccessible source.
    gate(&st, &owner, &request.environment)?;
    let digest = qed_core::sha256_hex(&serde_json::to_vec(&request).unwrap_or_default());
    match db::keyed(&st.db, owner.id, key, &digest).await? {
        db::Keyed::Make(key) => Ok(made(
            StatusCode::ACCEPTED,
            submit_keyed(&st, &owner, &request, via, Some(key)).await?,
        )),
        db::Keyed::Made(id) => Ok(made(StatusCode::OK, check_reply(&st, &owner, id).await?)),
        db::Keyed::InProgress => Err(in_progress()),
        db::Keyed::Conflict => Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "idempotency_key_reused",
            "This Idempotency-Key was sent with another request.",
            "Use a new key for each new check request.",
        )),
    }
}

fn in_progress() -> ApiError {
    let mut e = ApiError::new(
        StatusCode::CONFLICT,
        "check_in_progress",
        "This Idempotency-Key needs a retry.",
        "Send the same request again in a second to recover the check.",
    );
    e.header("retry-after", "1".into());
    e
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

/// `GET /api/v1/checks/{id}/verification`.
pub async fn verification(
    State(st): State<Shared>,
    owner: Owner,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    Ok(no_store(
        StatusCode::OK,
        verification_reply(&st, &owner, id).await?,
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
    read(&st)?;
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
    let checks = db::list(
        &st.db,
        owner.id,
        q.state.as_deref(),
        q.cursor,
        limit + 1,
        &owner.readable(&st),
    )
    .await?;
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
    check_reply(&st, &owner, id).await?;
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
    let (reader, owner_id) = (st.clone(), owner.id);
    let read = move || {
        let (st, token) = (reader.clone(), token.clone());
        async move {
            let Some(check) = db::get(&st.db, owner_id, id).await? else {
                return Ok(None);
            };
            // A grant can narrow while the check is being read. Check the credential
            // against the record we are about to send, even on the first or final event.
            if !owner_of(&st.db, &token)
                .await?
                .is_some_and(|o| o.id == owner_id && o.granted(&check.environment))
                || !st.checks.serving.admits_owner(&check.environment, owner_id)
                || !st.checks.enabled(&check.environment)
            {
                return Ok(None);
            }
            let (last, queued) = (check.state == "ended", check.state == "queued");
            Ok::<_, sqlx::Error>(Some(crate::live::Read {
                data: serde_json::to_value(reply(check)).unwrap_or_default(),
                last,
                every: if queued {
                    crate::live::QUEUED_EVERY
                } else {
                    crate::live::RUNNING_EVERY
                },
            }))
        }
    };
    // Each read above already checks the credential, including the first one.
    let allowed = || async { Some(true) };
    let events = crate::live::follow(&st.changes, slot, vec![id], "check", read, allowed);
    Ok(crate::live::respond(events))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_source_writes_have_bounded_slots_and_no_waiting_queue() {
        let checks = Checks::default();
        let held: Vec<_> = (0..SOURCE_PUTS)
            .map(|_| checks.reserve_source().unwrap())
            .collect();
        assert!(matches!(
            checks.reserve_source(),
            Err(CreateError::SourceUnavailable)
        ));
        drop(held);
        assert!(checks.reserve_source().is_ok());
    }

    /// An account never takes every upload slot of a process, whatever its limit.
    #[test]
    fn an_account_streams_at_most_one_less_than_the_process_slots() {
        assert_eq!(at_once(1, 2), 1);
        assert_eq!(at_once(2, 2), 1);
        assert_eq!(at_once(64, 2), 1);
        assert_eq!(at_once(2, 4), 2);
        assert_eq!(at_once(8, 4), 3);
        assert_eq!(at_once(4, 1), 1);
    }

    /// A failed release is tried again a few times at most.
    #[tokio::test]
    async fn a_key_release_is_tried_again() {
        let tries = std::sync::atomic::AtomicU32::new(0);
        let failing_twice = || async {
            if tries.fetch_add(1, Ordering::Relaxed) < 2 {
                Err(sqlx::Error::PoolTimedOut)
            } else {
                Ok(())
            }
        };
        assert!(record("test", failing_twice).await.is_ok());
        assert_eq!(tries.load(Ordering::Relaxed), 3);
        tries.store(0, Ordering::Relaxed);
        let never = || async {
            tries.fetch_add(1, Ordering::Relaxed);
            Err::<(), _>(sqlx::Error::PoolTimedOut)
        };
        assert!(record("test", never).await.is_err());
        assert_eq!(tries.load(Ordering::Relaxed), RECORD_ATTEMPTS);
    }

    /// A stopping process waits for the checks being made, up to its grace, and says it is
    /// stopping.
    #[tokio::test]
    async fn a_stopping_process_waits_for_the_checks_it_makes() {
        let tasks = Arc::new(Tasks::default());
        let release = Arc::new(Notify::new());
        let held = release.clone();
        let task = tasks.spawn(async move { held.notified().await });
        assert!(!tasks.stopping());
        assert!(!tasks.wait(Duration::from_millis(50)).await);
        assert!(tasks.stopping());
        release.notify_one();
        assert!(tasks.wait(Duration::from_secs(5)).await);
        task.await.unwrap();
        assert!(Arc::new(Tasks::default()).wait(Duration::ZERO).await);
    }

    /// A busy answer's `Retry-After` is when the first upload in the way likely ends: at the rate
    /// it kept, by its deadline at the latest, and by its deadline when it gave no length.
    #[test]
    fn a_busy_answer_says_when_an_upload_likely_ends() {
        let s = Duration::from_secs;
        let deadline = s(120);
        // Half of 1 MiB in 10 s: 10 s more.
        assert_eq!(ends_in(s(10), Some(1 << 20), 512 << 10, deadline), s(10));
        // No length: its deadline.
        assert_eq!(ends_in(s(10), None, 512 << 10, deadline), s(110));
        // Nothing read yet: its deadline.
        assert_eq!(ends_in(s(1), Some(1 << 20), 0, deadline), s(119));
        // Slower than its deadline allows: the deadline.
        assert_eq!(ends_in(s(100), Some(16 << 20), 1 << 20, deadline), s(20));
        let now = Instant::now();
        let upload = |ago: u64, declared: Option<u64>, read: u64| Upload {
            owner: Uuid::nil(),
            started: now - s(ago),
            declared,
            read: Arc::new(AtomicU64::new(read)),
        };
        let uploads = [upload(10, Some(1 << 20), 512 << 10), upload(5, None, 1)];
        assert_eq!(retry_after(uploads.iter(), deadline, now), 10);
        assert_eq!(retry_after([].iter(), deadline, now), 1);
    }
}
