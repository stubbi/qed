//! Prometheus metrics: requests and their latency by route and status, kept in memory and
//! served at `/metrics` in the text exposition format. The ingress must not route `/metrics`.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use axum::extract::{MatchedPath, Request, State};
use axum::http::header;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::state::Shared;

/// Statements the database stopped at the site's statement timeout (SQLSTATE 57014), and waits
/// for a lock it stopped at the lock timeout (55P03), answered to REST and MCP, and to pages.
static TIMEOUTS_API: AtomicU64 = AtomicU64::new(0);
static TIMEOUTS_PAGE: AtomicU64 = AtomicU64::new(0);
static LOCK_TIMEOUTS_API: AtomicU64 = AtomicU64::new(0);
static LOCK_TIMEOUTS_PAGE: AtomicU64 = AtomicU64::new(0);

/// Where a request the database stopped came from.
#[derive(Debug, Clone, Copy)]
pub enum Surface {
    /// REST and MCP.
    Api,
    Page,
}

/// Why the database stopped a statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// It ran past the statement timeout: a costly query, or a database too busy to finish it.
    Statement,
    /// It waited for a lock past the lock timeout: a table another task holds.
    Lock,
}

impl Stop {
    /// Why the database stopped `e`, if it did.
    pub fn of(e: &sqlx::Error) -> Option<Stop> {
        match e {
            sqlx::Error::Database(d) => match d.code().as_deref() {
                Some("57014") => Some(Stop::Statement),
                Some("55P03") => Some(Stop::Lock),
                _ => None,
            },
            _ => None,
        }
    }
}

/// Whether `e` is a statement the database stopped at the statement timeout.
pub fn is_statement_timeout(e: &sqlx::Error) -> bool {
    Stop::of(e) == Some(Stop::Statement)
}

/// Count a statement the database stopped, and log it.
pub fn stopped(stop: Stop, surface: Surface, e: &sqlx::Error) {
    tracing::warn!(error = %e, ?stop, ?surface, "the database stopped a statement");
    let counter = match (stop, surface) {
        (Stop::Statement, Surface::Api) => &TIMEOUTS_API,
        (Stop::Statement, Surface::Page) => &TIMEOUTS_PAGE,
        (Stop::Lock, Surface::Api) => &LOCK_TIMEOUTS_API,
        (Stop::Lock, Surface::Page) => &LOCK_TIMEOUTS_PAGE,
    };
    counter.fetch_add(1, Ordering::Relaxed);
}

/// Statements stopped at the statement timeout so far: (REST and MCP, pages).
pub fn statement_timeouts() -> (u64, u64) {
    (
        TIMEOUTS_API.load(Ordering::Relaxed),
        TIMEOUTS_PAGE.load(Ordering::Relaxed),
    )
}

/// Waits stopped at the lock timeout so far: (REST and MCP, pages).
pub fn lock_timeouts() -> (u64, u64) {
    (
        LOCK_TIMEOUTS_API.load(Ordering::Relaxed),
        LOCK_TIMEOUTS_PAGE.load(Ordering::Relaxed),
    )
}

/// Upper bounds of the latency buckets, in seconds.
const BUCKETS: [f64; 10] = [0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 10.0];

#[derive(Default, Clone)]
struct Series {
    count: u64,
    sum: f64,
    buckets: [u64; BUCKETS.len()],
}

/// Counters for every (method, route, status) seen.
#[derive(Default)]
pub struct Metrics {
    series: Mutex<BTreeMap<(String, String, u16), Series>>,
}

impl Metrics {
    fn observe(&self, method: &str, route: &str, status: u16, seconds: f64) {
        let Ok(mut m) = self.series.lock() else {
            return;
        };
        let s = m
            .entry((method.to_string(), route.to_string(), status))
            .or_default();
        s.count += 1;
        s.sum += seconds;
        for (i, b) in BUCKETS.iter().enumerate() {
            if seconds <= *b {
                s.buckets[i] += 1;
            }
        }
    }

    /// The text exposition format.
    pub fn render(&self) -> String {
        let mut out = String::from(
            "# HELP qed_http_requests_total Requests answered, by method, route and status.\n# TYPE qed_http_requests_total counter\n",
        );
        let Ok(m) = self.series.lock() else {
            return out;
        };
        for ((method, route, status), s) in m.iter() {
            out.push_str(&format!("qed_http_requests_total{{method=\"{method}\",route=\"{route}\",status=\"{status}\"}} {}\n", s.count));
        }
        out.push_str("# HELP qed_http_request_duration_seconds Time to answer, by method and route.\n# TYPE qed_http_request_duration_seconds histogram\n");
        let mut by_route: BTreeMap<(String, String), Series> = BTreeMap::new();
        for ((method, route, _), s) in m.iter() {
            let e = by_route.entry((method.clone(), route.clone())).or_default();
            e.count += s.count;
            e.sum += s.sum;
            for i in 0..BUCKETS.len() {
                e.buckets[i] += s.buckets[i];
            }
        }
        let (api, page) = statement_timeouts();
        out.push_str(&format!("# HELP qed_statement_timeouts_total Database statements stopped at the site's statement timeout, by where the request came from.\n# TYPE qed_statement_timeouts_total counter\nqed_statement_timeouts_total{{surface=\"api\"}} {api}\nqed_statement_timeouts_total{{surface=\"page\"}} {page}\n"));
        let (api, page) = lock_timeouts();
        out.push_str(&format!("# HELP qed_lock_timeouts_total Database statements stopped waiting for a lock at the site's lock timeout, by where the request came from.\n# TYPE qed_lock_timeouts_total counter\nqed_lock_timeouts_total{{surface=\"api\"}} {api}\nqed_lock_timeouts_total{{surface=\"page\"}} {page}\n"));
        for ((method, route), s) in by_route {
            for (i, b) in BUCKETS.iter().enumerate() {
                out.push_str(&format!("qed_http_request_duration_seconds_bucket{{method=\"{method}\",route=\"{route}\",le=\"{b}\"}} {}\n", s.buckets[i]));
            }
            out.push_str(&format!("qed_http_request_duration_seconds_bucket{{method=\"{method}\",route=\"{route}\",le=\"+Inf\"}} {}\n", s.count));
            out.push_str(&format!("qed_http_request_duration_seconds_sum{{method=\"{method}\",route=\"{route}\"}} {}\n", s.sum));
            out.push_str(&format!("qed_http_request_duration_seconds_count{{method=\"{method}\",route=\"{route}\"}} {}\n", s.count));
        }
        out
    }
}

/// Record every request. The route label is the matched route pattern, never the raw path, so
/// that the number of series stays small.
pub async fn record(State(st): State<Shared>, req: Request, next: Next) -> Response {
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|m| m.as_str().to_string())
        .unwrap_or_else(|| "unmatched".into());
    let method = req.method().to_string();
    let t = Instant::now();
    let resp = next.run(req).await;
    st.metrics.observe(
        &method,
        &route,
        resp.status().as_u16(),
        t.elapsed().as_secs_f64(),
    );
    resp
}

/// `/metrics`
pub async fn metrics(State(st): State<Shared>) -> Response {
    let mut body = st.metrics.render();
    if let Ok(c) = st.counts().await {
        body.push_str(&format!(
            "# HELP qed_listed_theorems Theorems listed, by status.\n# TYPE qed_listed_theorems gauge\nqed_listed_theorems{{status=\"verified\"}} {}\nqed_listed_theorems{{status=\"conditional\"}} {}\n# HELP qed_log_entries Entries in the attestation log.\n# TYPE qed_log_entries gauge\nqed_log_entries {}\n# HELP qed_fixtures_present 1 when the database holds development fixtures; must be 0 in production.\n# TYPE qed_fixtures_present gauge\nqed_fixtures_present {}\n# HELP qed_summary_age_seconds Seconds since the summary views behind the site's counts were computed.\n# TYPE qed_summary_age_seconds gauge\nqed_summary_age_seconds {}\n",
            c.verified, c.conditional, c.log_entries, u8::from(c.has_fixtures),
            c.counted_at.map(|t| (chrono::Utc::now() - t).num_seconds().max(0)).unwrap_or(-1)
        ));
    }
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    #[test]
    fn renders_counters_and_buckets() {
        let m = super::Metrics::default();
        m.observe("GET", "/t/{project}/{*name}", 200, 0.02);
        m.observe("GET", "/t/{project}/{*name}", 404, 0.004);
        let text = m.render();
        assert!(text.contains("qed_http_requests_total{method=\"GET\",route=\"/t/{project}/{*name}\",status=\"200\"} 1"));
        assert!(text.contains("le=\"0.005\"} 1"));
        assert!(text.contains("le=\"+Inf\"} 2"));
    }
}
