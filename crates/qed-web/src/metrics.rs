//! Prometheus metrics: requests and their latency by route and status, kept in memory and
//! served at `/metrics` in the text exposition format. The ingress must not route `/metrics`.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Instant;

use axum::extract::{MatchedPath, Request, State};
use axum::http::header;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::state::Shared;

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

/// The requests of the kind `export` the intake refused, by code (ADR 0056). The worker exports the
/// same counter with `at="check"` for what it refuses after intake.
fn render_export_check_refusals(out: &mut String, refusals: &[(&str, u64)]) {
    out.push_str("# HELP qed_export_check_refusals_total Requests of the kind export that were refused, by where and code.\n# TYPE qed_export_check_refusals_total counter\n");
    for (code, n) in refusals {
        out.push_str(&format!(
            "qed_export_check_refusals_total{{at=\"intake\",code=\"{code}\"}} {n}\n"
        ));
    }
}

/// `/metrics`
pub async fn metrics(State(st): State<Shared>) -> Response {
    let mut body = st.metrics.render();
    if let Some(registry) = &st.registry_packages {
        registry.render_cache_metrics(&mut body);
    }
    st.avatar_budget.render(&mut body);
    render_export_check_refusals(&mut body, &qed_core::export_check::intake_refusals());
    if let Ok(c) = st.counts().await {
        body.push_str(&format!(
            "# HELP qed_listed_theorems Theorems listed, by status.\n# TYPE qed_listed_theorems gauge\nqed_listed_theorems{{status=\"verified\"}} {}\nqed_listed_theorems{{status=\"conditional\"}} {}\n# HELP qed_log_entries Entries in the attestation log.\n# TYPE qed_log_entries gauge\nqed_log_entries {}\n# HELP qed_fixtures_present 1 when the database holds development fixtures; must be 0 in production.\n# TYPE qed_fixtures_present gauge\nqed_fixtures_present {}\n# HELP qed_summary_age_seconds Seconds since the summary views behind the site's counts were computed.\n# TYPE qed_summary_age_seconds gauge\nqed_summary_age_seconds {}\n",
            c.verified, c.conditional, c.log_entries, u8::from(c.has_fixtures),
            c.counted_at.map(|t| (chrono::Utc::now() - t).num_seconds().max(0)).unwrap_or(-1)
        ));
    }
    if st.cfg.indexnow_enabled
        && let Ok((waiting, age)) = qed_core::db::indexnow::backlog(&st.db).await
    {
        body.push_str(&format!(
            "# HELP qed_indexnow_queued Theorem pages waiting to be sent to IndexNow.\n# TYPE qed_indexnow_queued gauge\nqed_indexnow_queued {waiting}\n# HELP qed_indexnow_oldest_seconds Seconds the oldest page has waited for IndexNow.\n# TYPE qed_indexnow_oldest_seconds gauge\nqed_indexnow_oldest_seconds {age:.0}\n"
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
        m.observe("GET", "/explore", 200, 0.02);
        m.observe("GET", "/explore", 404, 0.004);
        let text = m.render();
        assert!(text.contains(
            "qed_http_requests_total{method=\"GET\",route=\"/explore\",status=\"200\"} 1"
        ));
        assert!(text.contains("le=\"0.005\"} 1"));
        assert!(text.contains("le=\"+Inf\"} 2"));
    }

    #[test]
    fn intake_refusals_render_by_code() {
        let mut out = String::new();
        super::render_export_check_refusals(
            &mut out,
            &[("export_checks_off", 3), ("kernel_budget", 1)],
        );
        assert!(out.contains("# TYPE qed_export_check_refusals_total counter"));
        assert!(out.contains(
            "qed_export_check_refusals_total{at=\"intake\",code=\"export_checks_off\"} 3\n"
        ));
        assert!(
            out.contains(
                "qed_export_check_refusals_total{at=\"intake\",code=\"kernel_budget\"} 1\n"
            )
        );
    }
}
