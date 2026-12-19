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
    pub async fn account(&self, st: &AppState, headers: &HeaderMap, ip: &str) -> Option<Uuid> {
        let token = crate::native::bearer(headers)?;
        let verification = token.starts_with("qedv_");
        if !verification && !token.starts_with("qed_") {
            return None;
        }
        let key = qed_core::sha256_hex(token.as_bytes());
        let now = Instant::now();
        if let Ok(seen) = self.seen.lock()
            && let Some((at, account)) = seen.get(&key)
            && now.duration_since(*at) < CALLER_TTL
        {
            return *account;
        }
        if !failures_allowed(&st.limiter, ip) {
            return None;
        }
        let found = if verification {
            match qed_core::db::verification_batches::owner(&st.db, token).await {
                Ok(owner) => Some(owner),
                Err(qed_core::db::verification_batches::Error::Unauthorized) => None,
                Err(e) => {
                    tracing::warn!(error = %e, "looking up a verification credential failed");
                    return None;
                }
            }
        } else {
            match qed_core::db::native::authenticate(&st.db, token).await {
                Ok(account) => account.map(|a| a.id),
                Err(e) => {
                    tracing::warn!(error = %e, "looking up an access token failed");
                    return None;
                }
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
        found
    }
}

/// The failed authentications an address may make a minute: as many as it may make reads.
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

/// Count one failed authentication of `ip`.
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

/// Count one request of `account` against `limit`'s window, at the account's limit.
pub(crate) async fn hit(st: &AppState, account: Uuid, limit: Limit) -> Decision {
    let limits = db::effective_or_default(&st.db, account).await;
    match window(&limits, limit) {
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
/// credential; else against its address, as before.
pub(crate) async fn mcp(
    st: &AppState,
    headers: Option<&HeaderMap>,
    ip: &str,
) -> Result<Decision, ApiError> {
    let account = match headers {
        Some(headers) => st.callers.account(st, headers, ip).await,
        None => None,
    };
    let what = "MCP requests a minute";
    match account {
        Some(account) => {
            let d = hit(st, account, Limit::McpRequestsPerMinute).await;
            if d.allowed {
                Ok(d)
            } else {
                Err(ApiError::account_limited(&d, what))
            }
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

/// Count one draft upload of `account`. Every upload counts in this process's window for the hour,
/// as before; new drafts are also counted from their rows, so the limit holds across replicas.
pub(crate) async fn draft(st: &AppState, account: Uuid) -> Result<Decision, ApiError> {
    let what = "new drafts an hour";
    let attempt = hit(st, account, Limit::DraftsPerHour).await;
    if !attempt.allowed {
        return Err(ApiError::account_limited(&attempt, what));
    }
    let (made, reset) = match qed_core::db::account_limits::drafts_window(&st.db, account).await {
        Ok(counted) => counted,
        Err(e) => {
            tracing::warn!(error = %e, %account, "counting an account's drafts failed");
            return Ok(attempt);
        }
    };
    let limit = i64::from(attempt.limit);
    let rows = Decision {
        allowed: made < limit,
        limit: attempt.limit,
        remaining: u32::try_from((limit - made - 1).max(0)).unwrap_or(0),
        reset,
    };
    if !rows.allowed {
        return Err(ApiError::account_limited(
            &Decision {
                remaining: 0,
                ..rows
            },
            what,
        ));
    }
    Ok(if rows.remaining < attempt.remaining {
        rows
    } else {
        attempt
    })
}

/// The account a request to `GET /api/v1/account/limits` is for: a QED access token's, or a
/// verification client's.
async fn account_of(st: &AppState, headers: &HeaderMap, ip: &str) -> Result<Uuid, ApiError> {
    match crate::native::bearer(headers) {
        Some(token) if token.starts_with("qedv_") => {
            if !failures_allowed(&st.limiter, ip) {
                return Err(ApiError::limited(
                    &failures_decision(&st.limiter, ip),
                    "failed authentications a minute",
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
        _ => crate::native::authenticate(st, Some(headers), ip)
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
    let account = account_of(&st, &headers, &ip).await?;
    let limits = db::effective(&st.db, account).await?;
    let usage = db::usage(&st.db, account).await?;
    let batch_access = db::has_batch_grant(&st.db, account).await?;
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
                Some(usage.batch_items_last_hour),
            ),
            batch_bytes_per_hour: value(
                Limit::BatchBytesPerHour,
                Some(usage.batch_bytes_last_hour),
            ),
            batch_items_in_flight: value(
                Limit::BatchItemsInFlight,
                Some(usage.batch_items_in_flight),
            ),
            check_requests_per_minute: value(Limit::CheckRequestsPerMinute, None),
            export_checks_in_flight: value(Limit::ExportChecksInFlight, None),
            kernel_seconds_past_30s_per_month: value(Limit::KernelSecondsPast30sPerMonth, None),
            upload_bytes_per_day: value(Limit::UploadBytesPerDay, None),
        },
    };
    Ok(crate::native::no_store(StatusCode::OK, body))
}
