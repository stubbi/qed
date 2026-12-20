//! The limits of an account on the site: which account a request's credential belongs to, its
//! windows a minute and an hour, its drafts counted from their rows, and
//! `GET /api/v1/account/limits`. The limits themselves are read from the database through
//! `qed_core::db::account_limits::effective`.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use qed_core::db::account_limits::{self as db, Limit, Limits};
use uuid::Uuid;

use crate::api::ApiError;
use crate::net::{Peer, client_ip};
use crate::ratelimit::{self, Decision, RateLimiter};
use crate::responses as r;
use crate::state::{AppState, Shared};

/// How long the account a credential belongs to is kept. It only picks which window a request
/// counts in: every handler still authenticates its request itself.
const CALLER_TTL: Duration = Duration::from_secs(30);

/// The account each credential seen lately belongs to, by the credential's SHA-256; `None` for one
/// that belongs to none.
#[derive(Default)]
pub struct Callers {
    seen: Mutex<HashMap<String, (Instant, Option<Uuid>)>>,
}

impl Callers {
    /// The account whose current credential (`Bearer qed_…` or `Bearer qedv_…`) `headers` carry,
    /// if any. A credential QED has not seen lately costs one query, limited per address as a
    /// failed sign-in is; one that belongs to no account counts as a failure.
    /// A refused or failed lookup must stop dispatch. Otherwise a private handler could
    /// authenticate the credential a second time without charging its account.
    pub async fn account(
        &self,
        st: &AppState,
        headers: &HeaderMap,
        ip: &str,
    ) -> Result<Option<Uuid>, ApiError> {
        // Match the module viewer, which accepts surrounding whitespace.
        let Some(token) = crate::native::bearer(headers).map(str::trim) else {
            return Ok(None);
        };
        let verification = token.starts_with("qedv_");
        if !verification && !token.starts_with("qed_") {
            return Ok(None);
        }
        let key = qed_core::sha256_hex(token.as_bytes());
        let now = Instant::now();
        if let Ok(seen) = self.seen.lock()
            && let Some((at, account)) = seen.get(&key)
            && now.duration_since(*at) < CALLER_TTL
        {
            return Ok(*account);
        }
        let decision = failures_decision(&st.limiter, ip);
        if !decision.allowed {
            return Err(ApiError::limited(
                &decision,
                "authentication requests a minute",
            ));
        }
        let found = if verification {
            match qed_core::db::verification_batches::owner(&st.db, token).await {
                Ok(owner) => Some(owner),
                Err(qed_core::db::verification_batches::Error::Unauthorized) => None,
                Err(e) => return Err(lookup_failed(e)),
            }
        } else {
            match qed_core::db::native::authenticate(&st.db, token).await {
                Ok(account) => account.map(|a| a.id),
                Err(e) => return Err(lookup_failed(e)),
            }
        };
        if found.is_none() {
            count_failure(&st.limiter, ip);
        }
        if let Ok(mut seen) = self.seen.lock() {
            if seen.len() >= 100_000 {
                seen.retain(|_, (at, _)| now.duration_since(*at) < CALLER_TTL);
                if seen.len() >= 100_000 {
                    seen.clear();
                }
            }
            seen.insert(key, (now, found));
        }
        Ok(found)
    }
}

fn lookup_failed(error: impl std::fmt::Display) -> ApiError {
    tracing::warn!(%error, "looking up a credential failed");
    let mut e = ApiError::unavailable(
        "QED could not check the credential.",
        "Send the request again in a minute.",
    );
    e.header("retry-after", "60".into());
    e
}

impl Callers {
    /// Whether `token` belongs to no account, as looked up within the last 30 s. That lookup
    /// already counted against its address, so a handler refuses it without counting it again.
    pub(crate) fn refused(&self, token: &str) -> bool {
        let key = qed_core::sha256_hex(token.as_bytes());
        self.seen.lock().is_ok_and(|seen| {
            seen.get(&key)
                .is_some_and(|(at, account)| account.is_none() && at.elapsed() < CALLER_TTL)
        })
    }
}

/// The authentications an address may make a minute: as many as it may make reads.
fn failures(ip: &str) -> (ratelimit::Limit, String) {
    (ratelimit::READ, format!("native-auth:{ip}"))
}

/// Whether `ip` has failed authentications left in this window.
pub(crate) fn failures_allowed(limiter: &RateLimiter, ip: &str) -> bool {
    let (limit, key) = failures(ip);
    limiter.peek(limit, &key).allowed
}

/// The decision when `ip` has none left, for its error.
pub(crate) fn failures_decision(limiter: &RateLimiter, ip: &str) -> Decision {
    let (limit, key) = failures(ip);
    limiter.peek(limit, &key)
}

/// Count one authentication of `ip`: a failed one, or one of an account not raised above its
/// plan.
pub(crate) fn count_failure(limiter: &RateLimiter, ip: &str) {
    let (limit, key) = failures(ip);
    limiter.hit(limit, &key);
}

/// The in-memory window of a limit counted a minute or an hour, at the account's value.
fn window(limits: &Limits, limit: Limit) -> Option<ratelimit::Limit> {
    let (name, window) = match limit {
        Limit::ApiRequestsPerMinute => ("account-api", 60),
        Limit::McpRequestsPerMinute => ("account-mcp", 60),
        Limit::DraftsPerHour => ("account-drafts", 3600),
        _ => return None,
    };
    Some(ratelimit::Limit {
        name,
        limit: limits.per_window(limit),
        window,
    })
}

/// Whether a request of an account with `limits` also counts against its address, as every
/// request did before limits per account: unless the operator raised `limit` for it above its
/// plan's value. A few accounts on one address then get no more from it than before, and a raised
/// account, such as the throughput benchmark's, gets what it was given. Raising the plan raises no
/// account above it.
pub(crate) fn per_address(limits: &Limits, limit: Limit) -> bool {
    !limits.raised(limit)
}

/// [`per_address`] for `account`, read through the cache.
pub(crate) async fn counts_per_address(st: &AppState, account: Uuid, limit: Limit) -> bool {
    per_address(&db::effective_or_default(&st.db, account).await, limit)
}

/// Count one request of `account` against `limit`, at the account's limit; and against the
/// address's window `address` (`ratelimit::READ` or `MCP`, its address, what it counts) unless the
/// account was raised above its plan ([`per_address`]). The answer is the account's.
pub(crate) async fn request(
    st: &AppState,
    account: Uuid,
    limit: Limit,
    address: Option<(ratelimit::Limit, &str, &str)>,
) -> Result<Decision, ApiError> {
    let limits = db::effective_or_default(&st.db, account).await;
    if let Some((window, ip, what)) = address
        && per_address(&limits, limit)
    {
        let d = st.limiter.hit(window, ip);
        if !d.allowed {
            return Err(ApiError::limited(&d, what));
        }
    }
    let d = count(st, &limits, account, limit);
    if d.allowed {
        Ok(d)
    } else {
        Err(ApiError::account_limited(&d, limit.what()))
    }
}

/// Count one request of `account` against `limit`'s window, at the account's limit.
pub(crate) async fn hit(st: &AppState, account: Uuid, limit: Limit) -> Decision {
    let limits = db::effective_or_default(&st.db, account).await;
    count(st, &limits, account, limit)
}

fn count(st: &AppState, limits: &Limits, account: Uuid, limit: Limit) -> Decision {
    match window(limits, limit) {
        Some(w) => st.limiter.hit(w, &account.to_string()),
        None => Decision {
            allowed: true,
            limit: limits.per_window(limit),
            remaining: limits.per_window(limit),
            reset: 0,
        },
    }
}

/// Count one MCP request: against its account, at the account's limit, when it carries a current
/// credential, and against its address as before unless the account was raised; else against its
/// address alone.
pub(crate) async fn mcp(
    st: &AppState,
    headers: Option<&HeaderMap>,
    ip: &str,
) -> Result<Decision, ApiError> {
    let account = match headers {
        Some(headers) => st.callers.account(st, headers, ip).await?,
        None => None,
    };
    let what = "MCP requests a minute";
    match account {
        Some(account) => {
            request(
                st,
                account,
                Limit::McpRequestsPerMinute,
                Some((ratelimit::MCP, ip, what)),
            )
            .await
        }
        None => {
            let d = st.limiter.hit(ratelimit::MCP, ip);
            if d.allowed {
                Ok(d)
            } else {
                Err(ApiError::limited(&d, what))
            }
        }
    }
}

/// Count every upload in this process's hourly window, even a refused body or a resend.
/// `native::enqueue_at` checks the shared limit when it inserts a new draft.
pub(crate) async fn draft(st: &AppState, account: Uuid) -> Result<(), ApiError> {
    let attempt = hit(st, account, Limit::DraftsPerHour).await;
    if !attempt.allowed {
        return Err(ApiError::account_limited(
            &attempt,
            Limit::DraftsPerHour.what(),
        ));
    }
    Ok(())
}

/// The account a request to `GET /api/v1/account/limits` is for: a QED access token's, or a
/// verification client's.
async fn account_of(
    st: &AppState,
    headers: &HeaderMap,
    ip: &str,
    limit: Limit,
) -> Result<Uuid, ApiError> {
    match crate::native::bearer(headers) {
        Some(token) if token.starts_with("qedv_") => {
            if st.callers.refused(token) {
                return Err(crate::native::unauthenticated());
            }
            if !failures_allowed(&st.limiter, ip) {
                return Err(ApiError::limited(
                    &failures_decision(&st.limiter, ip),
                    "authentication requests a minute",
                ));
            }
            match qed_core::db::verification_batches::owner(&st.db, token).await {
                Ok(owner) => Ok(owner),
                Err(qed_core::db::verification_batches::Error::Database(e)) => Err(e.into()),
                Err(_) => {
                    count_failure(&st.limiter, ip);
                    Err(crate::native::unauthenticated())
                }
            }
        }
        _ => crate::native::authenticate_for(st, Some(headers), ip, limit)
            .await
            .map(|a| a.id),
    }
}

/// `GET /api/v1/account/limits`: the limits in force for the account the credential belongs to,
/// where each comes from, and what the account used of it where QED counts that.
pub(crate) async fn get(
    State(st): State<Shared>,
    Peer(peer): Peer,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let ip = client_ip(&headers, peer, st.cfg.trust_proxy);
    let body = reply(&st, &headers, &ip, Limit::ApiRequestsPerMinute).await?;
    Ok(crate::native::no_store(StatusCode::OK, body))
}

/// The answer of `GET /api/v1/account/limits` and of the MCP tool `get_account_limits`.
pub(crate) async fn reply(
    st: &AppState,
    headers: &HeaderMap,
    ip: &str,
    limit: Limit,
) -> Result<r::AccountLimits, ApiError> {
    let account = account_of(st, headers, ip, limit).await?;
    let limits = db::effective(&st.db, account).await?;
    let batch_access = db::has_batch_grant(&st.db, account).await?;
    let usage = db::usage(&st.db, account, batch_access).await?;
    // The batch limits apply to an account with a grant; without one, nothing is counted.
    let batch = |used: i64| batch_access.then_some(used);
    let windowed = |limit: Limit| {
        window(&limits, limit).map(|w| i64::from(st.limiter.count(w, &account.to_string())))
    };
    let value = |limit: Limit, used: Option<i64>| r::LimitValue {
        limit: limits.get(limit),
        from: if limits.overridden(limit) {
            r::LimitFrom::Account
        } else {
            r::LimitFrom::Plan
        },
        used,
    };
    let body = r::AccountLimits {
        account,
        plan: limits.plan.clone(),
        batch_access,
        limits: r::LimitValues {
            api_requests_per_minute: value(
                Limit::ApiRequestsPerMinute,
                windowed(Limit::ApiRequestsPerMinute),
            ),
            mcp_requests_per_minute: value(
                Limit::McpRequestsPerMinute,
                windowed(Limit::McpRequestsPerMinute),
            ),
            drafts_per_hour: value(Limit::DraftsPerHour, Some(usage.drafts_last_hour)),
            batch_items_per_hour: value(
                Limit::BatchItemsPerHour,
                batch(usage.batch_items_last_hour),
            ),
            batch_bytes_per_hour: value(
                Limit::BatchBytesPerHour,
                batch(usage.batch_bytes_last_hour),
            ),
            batch_items_in_flight: value(
                Limit::BatchItemsInFlight,
                batch(usage.batch_items_in_flight),
            ),
            check_requests_per_minute: value(Limit::CheckRequestsPerMinute, None),
            export_checks_in_flight: value(Limit::ExportChecksInFlight, None),
            kernel_seconds_past_30s_per_month: value(Limit::KernelSecondsPast30sPerMonth, None),
            upload_bytes_per_day: value(Limit::UploadBytesPerDay, None),
        },
    };
    Ok(body)
}
