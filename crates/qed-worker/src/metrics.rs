//! Prometheus metrics, served at `/metrics` beside `/healthz`.

use std::sync::LazyLock;

use prometheus::{
    Encoder, HistogramOpts, HistogramVec, IntCounter, IntCounterVec, IntGauge, IntGaugeVec, Opts,
    Registry, TextEncoder,
};
use qed_core::run::StepRecord;

pub static REGISTRY: LazyLock<Registry> = LazyLock::new(Registry::new);

fn register<T: prometheus::core::Collector + Clone + 'static>(c: T) -> T {
    // Registration fails only for a duplicate name, which is a programming error caught by the tests.
    let _ = REGISTRY.register(Box::new(c.clone()));
    c
}

static RUNS: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register(
        IntCounterVec::new(
            Opts::new("qed_runs_total", "Verification runs recorded, by result"),
            &["result"],
        )
        .expect("valid metric"),
    )
});
static RUN_SECONDS: LazyLock<HistogramVec> = LazyLock::new(|| {
    register(
        HistogramVec::new(
            HistogramOpts::new("qed_run_seconds", "Wall time of a verification run").buckets(vec![
                10.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0, 3600.0, 14400.0,
            ]),
            &["result"],
        )
        .expect("valid metric"),
    )
});
static STEP_SECONDS: LazyLock<HistogramVec> = LazyLock::new(|| {
    register(
        HistogramVec::new(
            HistogramOpts::new(
                "qed_step_seconds",
                "Wall time of a step, by kind and verdict",
            )
            .buckets(vec![0.1, 1.0, 5.0, 15.0, 60.0, 300.0, 1800.0]),
            &["kind", "verdict"],
        )
        .expect("valid metric"),
    )
});
static JOBS: LazyLock<IntGaugeVec> = LazyLock::new(|| {
    register(
        IntGaugeVec::new(
            Opts::new("qed_jobs", "Jobs by kind and state"),
            &["kind", "state"],
        )
        .expect("valid metric"),
    )
});
static HEAD: LazyLock<IntGauge> = LazyLock::new(|| {
    register(
        IntGauge::new(
            "qed_log_head_seq",
            "Sequence number of the last signed head",
        )
        .expect("valid metric"),
    )
});

static MIGRATING: LazyLock<IntGauge> = LazyLock::new(|| {
    register(
        IntGauge::new(
            "qed_migrating",
            "1 while the worker applies the migrations at start, 0 after",
        )
        .expect("valid metric"),
    )
});
static MIGRATION_ATTEMPTS: LazyLock<IntCounter> = LazyLock::new(|| {
    register(
        IntCounter::new(
            "qed_migration_failed_attempts_total",
            "Tries of the migrations that could not take their locks and were tried again",
        )
        .expect("valid metric"),
    )
});

/// Define every metric. Called once at start-up, so that a bad definition stops the worker there
/// rather than at its first run.
pub fn init() {
    LazyLock::force(&RUNS);
    LazyLock::force(&RUN_SECONDS);
    LazyLock::force(&STEP_SECONDS);
    LazyLock::force(&JOBS);
    LazyLock::force(&HEAD);
    LazyLock::force(&MIGRATING);
    LazyLock::force(&MIGRATION_ATTEMPTS);
}

/// The worker started or ended applying the migrations.
pub fn migrating(on: bool) {
    MIGRATING.set(i64::from(on));
}

/// A try of the migrations could not take its locks, and is tried again.
pub fn migration_failed() {
    MIGRATION_ATTEMPTS.inc();
}

/// What `/healthz` answers: `migrating` while the migrations run, so that a probe sees the
/// worker alive through a long one, and `ok` after.
fn health() -> &'static str {
    if MIGRATING.get() == 1 {
        "migrating"
    } else {
        "ok"
    }
}

pub fn run_finished(result: &str, secs: f64) {
    RUNS.with_label_values(&[result]).inc();
    RUN_SECONDS.with_label_values(&[result]).observe(secs);
}

pub fn step_finished(s: &StepRecord) {
    let kind = serde_json::to_value(s.kind)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default();
    STEP_SECONDS
        .with_label_values(&[kind.as_str(), s.verdict.as_str()])
        .observe(s.wall_ms as f64 / 1000.0);
}

pub fn head_signed(seq: u64) {
    HEAD.set(seq as i64);
}

pub async fn refresh(pool: &sqlx::PgPool) -> anyhow::Result<()> {
    for (kind, state, n) in qed_core::db::jobs::counts(pool).await? {
        JOBS.with_label_values(&[kind.as_str(), state.as_str()])
            .set(n);
    }
    Ok(())
}

pub fn render() -> String {
    let mut buf = Vec::new();
    let _ = TextEncoder::new().encode(&REGISTRY.gather(), &mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

/// Serve `/metrics` and `/healthz` on `addr`.
pub async fn serve(addr: String) -> anyhow::Result<()> {
    use axum::{Router, routing::get};
    let _ = (
        &*RUNS,
        &*RUN_SECONDS,
        &*STEP_SECONDS,
        &*JOBS,
        &*HEAD,
        &*MIGRATING,
    );
    let app = Router::new()
        .route("/metrics", get(|| async { render() }))
        .route("/healthz", get(|| async { health() }));
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

/// Serve `/healthz` alone on `addr`, the port the kubelet probes.
pub async fn serve_health(addr: String) -> anyhow::Result<()> {
    use axum::{Router, routing::get};
    let app = Router::new().route("/healthz", get(|| async { health() }));
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn metrics_render() {
        super::run_finished("pass", 12.0);
        super::head_signed(3);
        let text = super::render();
        assert!(text.contains("qed_runs_total{result=\"pass\"} 1"));
        assert!(text.contains("qed_log_head_seq 3"));
    }
}
