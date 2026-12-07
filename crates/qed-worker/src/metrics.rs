//! Prometheus metrics, served at `/metrics` beside `/healthz`.

use std::sync::{LazyLock, Mutex, MutexGuard};

use prometheus::{
    Encoder, HistogramOpts, HistogramVec, IntCounterVec, IntGauge, IntGaugeVec, Opts, Registry,
    TextEncoder,
};
use qed_core::{
    db::{jobs, log},
    run::StepRecord,
};

pub static REGISTRY: LazyLock<Registry> = LazyLock::new(Registry::new);
static SNAPSHOT: Mutex<()> = Mutex::new(());

fn lock_snapshot() -> MutexGuard<'static, ()> {
    SNAPSHOT.lock().unwrap_or_else(|error| error.into_inner())
}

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
static OLDEST_QUEUED: LazyLock<IntGauge> = LazyLock::new(|| {
    register(
        IntGauge::new(
            "qed_queue_oldest_queued_seconds",
            "Time the oldest job that is ready to run has waited, in seconds",
        )
        .expect("valid metric"),
    )
});
static SNAPSHOT_AT: LazyLock<IntGauge> = LazyLock::new(|| {
    register(
        IntGauge::new(
            "qed_queue_snapshot_unixtime_seconds",
            "Unix timestamp of the last successful database snapshot",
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
static HEAD_SIGNED_AT: LazyLock<IntGauge> = LazyLock::new(|| {
    register(
        IntGauge::new(
            "qed_log_head_signed_timestamp_seconds",
            "Unix timestamp of the last signed head, in seconds",
        )
        .expect("valid metric"),
    )
});
static OLDEST_UNSIGNED_AT: LazyLock<IntGauge> = LazyLock::new(|| {
    register(
        IntGauge::new(
            "qed_log_oldest_unsigned_timestamp_seconds",
            "Unix timestamp of the oldest entry not covered by a signed head",
        )
        .expect("valid metric"),
    )
});

static OLDEST_UNANCHORED_AT: LazyLock<IntGauge> = LazyLock::new(|| {
    register(
        IntGauge::new(
            "qed_log_oldest_unanchored_timestamp_seconds",
            "Unix timestamp of the oldest signed head not anchored in Rekor, in seconds; 0 if none",
        )
        .expect("valid metric"),
    )
});

static MODULES: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register(
        IntCounterVec::new(
            Opts::new(
                "qed_module_reuse_total",
                "Challenge modules a run looked up in the module registry, by outcome: \
                 reused, built (no record), refused (a record the run did not use), error, or \
                 rebuilt (a run that re-checks a verdict looks nothing up)",
            ),
            &["outcome"],
        )
        .expect("valid metric"),
    )
});
static MODULE_REBUILDS: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register(
        IntCounterVec::new(
            Opts::new(
                "qed_module_rebuilds_total",
                "Compiled modules a run built whose key already had a record, by whether the \
                 bytes are the record's: same or different (a build that is not reproducible, or \
                 a wrong record)",
            ),
            &["bytes"],
        )
        .expect("valid metric"),
    )
});
static MODULES_RECORDED: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register(
        IntCounterVec::new(
            Opts::new(
                "qed_modules_recorded_total",
                "Compiled modules recorded in the module registry, by visibility",
            ),
            &["visibility"],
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
    LazyLock::force(&OLDEST_QUEUED);
    LazyLock::force(&SNAPSHOT_AT);
    LazyLock::force(&HEAD);
    LazyLock::force(&HEAD_SIGNED_AT);
    LazyLock::force(&OLDEST_UNSIGNED_AT);
    LazyLock::force(&OLDEST_UNANCHORED_AT);
    LazyLock::force(&MODULES);
    LazyLock::force(&MODULES_RECORDED);
    LazyLock::force(&MODULE_REBUILDS);
}

/// The outcome of one challenge module's lookup: `reused`, `built`, `refused`, `error` or
/// `rebuilt`.
pub fn module_lookup(outcome: &str) {
    MODULES.with_label_values(&[outcome]).inc();
}

/// A module built again under a key that had a record: `same` or `different` bytes.
pub fn module_rebuilt(bytes: &str) {
    MODULE_REBUILDS.with_label_values(&[bytes]).inc();
}

pub fn modules_recorded(visibility: &str, n: u64) {
    MODULES_RECORDED.with_label_values(&[visibility]).inc_by(n);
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

fn set_head(head: &log::HeadMetrics) {
    HEAD.set(head.seq);
    HEAD_SIGNED_AT.set(head.signed_timestamp_seconds);
    OLDEST_UNSIGNED_AT.set(head.oldest_unsigned_timestamp_seconds);
    OLDEST_UNANCHORED_AT.set(head.oldest_unanchored_timestamp_seconds);
}

fn set_queue(groups: &[jobs::MetricGroup], snapshot_at: i64) {
    JOBS.reset();
    for group in groups {
        JOBS.with_label_values(&[&group.kind, &group.state])
            .set(group.count);
    }
    OLDEST_QUEUED.set(
        groups
            .iter()
            .map(|g| g.oldest_queued_seconds)
            .max()
            .unwrap_or(0),
    );
    SNAPSHOT_AT.set(snapshot_at);
}

pub async fn refresh(pool: &sqlx::PgPool, classes: &[String]) -> Result<(), sqlx::Error> {
    // Use the start of the successful read so a slow query never makes old data look newer.
    let snapshot_at = chrono::Utc::now().timestamp();
    let (groups, head) =
        tokio::try_join!(jobs::metric_groups(pool, classes), log::head_metrics(pool))?;
    // Scrapes see either the previous snapshot or the replacement, including removed labels.
    let _guard = lock_snapshot();
    set_queue(&groups, snapshot_at);
    set_head(&head);
    Ok(())
}

pub fn render() -> String {
    let _guard = lock_snapshot();
    let mut buf = Vec::new();
    let _ = TextEncoder::new().encode(&REGISTRY.gather(), &mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

/// Serve `/metrics` and `/healthz` on `addr`.
pub async fn serve(addr: String) -> anyhow::Result<()> {
    use axum::{Router, routing::get};
    init();
    let app = Router::new()
        .route("/metrics", get(|| async { render() }))
        .route("/healthz", get(|| async { "ok" }));
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

/// Serve `/healthz` alone on `addr`, the port the kubelet probes.
pub async fn serve_health(addr: String) -> anyhow::Result<()> {
    use axum::{Router, routing::get};
    let app = Router::new().route("/healthz", get(|| async { "ok" }));
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn metrics_render() {
        super::run_finished("pass", 12.0);
        super::module_lookup("reused");
        super::modules_recorded("public", 2);
        super::module_rebuilt("different");
        let sampled_at = 1_767_456_010;
        {
            let _guard = super::lock_snapshot();
            super::set_head(&super::log::HeadMetrics {
                seq: 3,
                signed_timestamp_seconds: 1_767_456_000,
                oldest_unsigned_timestamp_seconds: 1_767_456_005,
                oldest_unanchored_timestamp_seconds: 1_767_456_001,
            });
            super::set_queue(
                &[super::jobs::MetricGroup {
                    kind: "verify".into(),
                    state: "queued".into(),
                    count: 2,
                    oldest_queued_seconds: 90,
                }],
                sampled_at,
            );
        }
        let text = super::render();
        assert!(text.contains("qed_runs_total{result=\"pass\"} 1"));
        assert!(text.contains("qed_module_reuse_total{outcome=\"reused\"} 1"));
        assert!(text.contains("qed_modules_recorded_total{visibility=\"public\"} 2"));
        assert!(text.contains("qed_module_rebuilds_total{bytes=\"different\"} 1"));
        assert!(text.contains("qed_log_head_seq 3"));
        assert!(text.contains("qed_log_head_signed_timestamp_seconds 1767456000"));
        assert!(text.contains("qed_log_oldest_unsigned_timestamp_seconds 1767456005"));
        assert!(text.contains("qed_log_oldest_unanchored_timestamp_seconds 1767456001"));
        assert!(text.contains("qed_jobs{kind=\"verify\",state=\"queued\"} 2"));
        assert!(text.contains("qed_queue_oldest_queued_seconds 90"));
        assert!(text.contains("qed_queue_snapshot_unixtime_seconds 1767456010"));

        let pool = sqlx::PgPool::connect_lazy("postgresql://localhost/qed").unwrap();
        pool.close().await;
        assert!(super::refresh(&pool, &["S".into()]).await.is_err());
        let text = super::render();
        assert!(text.contains("qed_queue_oldest_queued_seconds 90"));
        assert!(text.contains("qed_queue_snapshot_unixtime_seconds 1767456010"));

        {
            let _guard = super::lock_snapshot();
            super::set_queue(
                &[super::jobs::MetricGroup {
                    kind: "verify".into(),
                    state: "done".into(),
                    count: 2,
                    oldest_queued_seconds: 0,
                }],
                sampled_at + 30,
            );
        }
        let text = super::render();
        assert!(!text.contains("qed_jobs{kind=\"verify\",state=\"queued\"}"));
        assert!(text.contains("qed_jobs{kind=\"verify\",state=\"done\"} 2"));
        assert!(text.contains("qed_queue_oldest_queued_seconds 0"));
        assert!(text.contains("qed_queue_snapshot_unixtime_seconds 1767456040"));
    }
}
