//! Prometheus metrics, served at `/metrics` beside `/healthz`.

use std::sync::LazyLock;

use prometheus::{
    Encoder, HistogramOpts, HistogramVec, IntCounterVec, IntGauge, IntGaugeVec, Opts, Registry,
    TextEncoder,
};
use qed_core::attestation::Subject;
use qed_core::run::{StepRecord, StepVerdict};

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
static LAKE_PACKAGE: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register(
        IntCounterVec::new(
            Opts::new(
                "qed_lake_package_total",
                "Project runs whose fetch step passed, by whether the sandboxed lakefile reader gave a package name",
            ),
            &["outcome"],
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

/// Define every metric. Called once at start-up, so that a bad definition stops the worker there
/// rather than at its first run.
pub fn init() {
    LazyLock::force(&RUNS);
    LazyLock::force(&RUN_SECONDS);
    LazyLock::force(&STEP_SECONDS);
    LazyLock::force(&JOBS);
    LazyLock::force(&LAKE_PACKAGE);
    LazyLock::force(&HEAD);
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

/// Count a run the worker has recorded: its result and wall time, and for a project run whether
/// its `fetch:source` step recorded the package name ([`lake_package`]).
pub fn run_recorded(subject: &Subject, steps: &[StepRecord], result: &str, secs: f64) {
    run_finished(result, secs);
    if matches!(subject, Subject::Project(_)) {
        lake_package(steps);
    }
}

/// Count whether a project run's `fetch:source` step recorded the package name its lakefile
/// declares. A theorem page writes a `require` entry only with one, so a reader that fails in every
/// run (an image without the subcommand, a sandbox that refuses it) shows here before users notice.
pub fn lake_package(steps: &[StepRecord]) {
    if let Some(outcome) = lake_package_outcome(steps) {
        LAKE_PACKAGE.with_label_values(&[outcome]).inc();
    }
}

/// `named` or `none` for a project run whose `fetch:source` step passed; nothing for a run that
/// never fetched.
fn lake_package_outcome(steps: &[StepRecord]) -> Option<&'static str> {
    let fetch = steps
        .iter()
        .find(|s| s.name == "fetch:source" && s.verdict == StepVerdict::Ok)?;
    Some(if fetch.outputs.contains_key("lake_package") {
        "named"
    } else {
        "none"
    })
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
        &*LAKE_PACKAGE,
        &*HEAD,
    );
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
    #[test]
    fn metrics_render() {
        super::run_finished("pass", 12.0);
        super::head_signed(3);
        let text = super::render();
        assert!(text.contains("qed_runs_total{result=\"pass\"} 1"));
        assert!(text.contains("qed_log_head_seq 3"));
    }

    #[test]
    fn project_fetches_count_whether_they_named_the_package() {
        use qed_core::run::{StepKind, StepRecord, StepVerdict};
        let step = |name: &str, verdict: StepVerdict, package: Option<&str>| StepRecord {
            idx: 0,
            name: name.into(),
            kind: StepKind::Fetch,
            command: vec![],
            image: String::new(),
            sandbox: "none".into(),
            started_at: String::new(),
            finished_at: String::new(),
            wall_ms: 0,
            cpu_ms: 0,
            peak_memory_bytes: 0,
            exit_code: Some(0),
            signal: None,
            verdict,
            counts: true,
            reason: String::new(),
            log: None,
            outputs: package
                .map(|p| [("lake_package".to_string(), serde_json::json!(p))].into())
                .unwrap_or_default(),
        };
        let outcome = |steps: &[StepRecord]| super::lake_package_outcome(steps);
        assert_eq!(
            outcome(&[step("fetch:source", StepVerdict::Ok, Some("mathlib"))]),
            Some("named")
        );
        assert_eq!(
            outcome(&[step("fetch:source", StepVerdict::Ok, None)]),
            Some("none")
        );
        // A fetch that failed never ran the reader to the end; a run with no fetch step is no project.
        assert_eq!(
            outcome(&[step("fetch:source", StepVerdict::Fault, None)]),
            None
        );
        assert_eq!(outcome(&[step("build", StepVerdict::Ok, None)]), None);
        super::lake_package(&[step("fetch:source", StepVerdict::Ok, None)]);
        assert!(super::render().contains("qed_lake_package_total{outcome=\"none\"} 1"));

        // The worker counts a recorded project run, and no pair run.
        use qed_core::attestation::{PairSubject, ProjectSubject, Subject};
        let named = || super::LAKE_PACKAGE.with_label_values(&["named"]).get();
        let before = named();
        let project = Subject::Project(ProjectSubject {
            source: "submissions".into(),
            external_id: "x".into(),
            repo: "https://github.com/example/x".into(),
            commit: "0".repeat(40),
            toolchain_file: "leanprover/lean4:v4.36.0".into(),
            manifest_sha256: String::new(),
        });
        let fetched = [step("fetch:source", StepVerdict::Ok, Some("x"))];
        super::run_recorded(&project, &fetched, "fail", 1.0);
        assert_eq!(named(), before + 1);
        let pair = Subject::Pair(PairSubject {
            source: "catalogue".into(),
            external_id: "y".into(),
            origin: None,
            inputs: vec![],
            target: "T.main".into(),
            target_module: "T".into(),
            candidates: vec![],
        });
        super::run_recorded(&pair, &fetched, "fail", 1.0);
        assert_eq!(named(), before + 1, "a pair run is not counted");
    }
}
