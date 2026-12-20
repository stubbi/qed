//! The metrics of slots (docs/operations.md, "Slots"). For slots they take the place of the pod
//! phase alert `QedVerificationPodPending`: a slot waits as `Running`, and a pool that cannot
//! refill shows as `qed_slot_ready` at 0 with `qed_slot_faults_total{why="refill"}` rising.

use std::sync::LazyLock;
use std::time::Duration;

use prometheus::{HistogramOpts, HistogramVec, IntCounterVec, IntGaugeVec, Opts};
use qed_verify::slot::RoleKind;

fn register<T: prometheus::core::Collector + Clone + 'static>(c: T) -> T {
    let _ = crate::metrics::REGISTRY.register(Box::new(c.clone()));
    c
}

static READY: LazyLock<IntGaugeVec> = LazyLock::new(|| {
    register(
        IntGaugeVec::new(
            Opts::new("qed_slot_ready", "Ready slots of a pool, by role and pool"),
            &["role", "pool"],
        )
        .expect("valid metric"),
    )
});

static REFILL: LazyLock<HistogramVec> = LazyLock::new(|| {
    register(
        HistogramVec::new(
            HistogramOpts::new(
                "qed_slot_refill_seconds",
                "From a slot pod's creation to its role finishing preparation, by role",
            )
            .buckets(vec![0.5, 1.0, 2.0, 5.0, 10.0, 30.0, 60.0, 300.0]),
            &["role"],
        )
        .expect("valid metric"),
    )
});

static ROUND_TRIP: LazyLock<HistogramVec> = LazyLock::new(|| {
    register(
        HistogramVec::new(
            HistogramOpts::new(
                "qed_slot_attach_round_trip_seconds",
                "From the attach to a slot to its result frame, by role",
            )
            .buckets(vec![0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 15.0, 60.0]),
            &["role"],
        )
        .expect("valid metric"),
    )
});

static EXIT_TO_WATCH: LazyLock<HistogramVec> = LazyLock::new(|| {
    register(
        HistogramVec::new(
            HistogramOpts::new(
                "qed_slot_exit_to_watch_seconds",
                "From a slot's result frame to the worker seeing its exit in the API server, by role",
            )
            .buckets(vec![0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 15.0]),
            &["role"],
        )
        .expect("valid metric"),
    )
});

static LEASES: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register(
        IntCounterVec::new(
            Opts::new(
                "qed_slot_leases_total",
                "Steps that asked for a slot, by role and outcome: served, none_ready, too_large, fault, budget, claim_lost",
            ),
            &["role", "outcome"],
        )
        .expect("valid metric"),
    )
});

static FAULTS: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register(
        IntCounterVec::new(
            Opts::new(
                "qed_slot_faults_total",
                "Slot faults, by role and what failed: refill, lease, attach, frame, seal, hash, size, exit, watch, …",
            ),
            &["role", "why"],
        )
        .expect("valid metric"),
    )
});

static PATHS: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register(
        IntCounterVec::new(
            Opts::new(
                "qed_slot_step_paths_total",
                "Steps of chosen runs that a slot could serve, by the path that served them: slot or job",
            ),
            &["path"],
        )
        .expect("valid metric"),
    )
});

/// Register the metrics, so that they show before the first slot.
pub fn describe() {
    LazyLock::force(&READY);
    LazyLock::force(&REFILL);
    LazyLock::force(&ROUND_TRIP);
    LazyLock::force(&EXIT_TO_WATCH);
    LazyLock::force(&LEASES);
    LazyLock::force(&FAULTS);
    LazyLock::force(&PATHS);
}

pub(super) fn ready(role: &str, pool: &str, n: usize) {
    READY.with_label_values(&[role, pool]).set(n as i64);
}

pub(super) fn refilled(role: RoleKind, took: Duration) {
    REFILL
        .with_label_values(&[role.as_str()])
        .observe(took.as_secs_f64());
}

pub(super) fn observe(role: RoleKind, round_trip: Duration, exit_to_watch: Duration) {
    ROUND_TRIP
        .with_label_values(&[role.as_str()])
        .observe(round_trip.as_secs_f64());
    EXIT_TO_WATCH
        .with_label_values(&[role.as_str()])
        .observe(exit_to_watch.as_secs_f64());
}

pub(super) fn lease(role: RoleKind, outcome: &str) {
    LEASES.with_label_values(&[role.as_str(), outcome]).inc();
}

pub(super) fn fault(role: RoleKind, why: &str) {
    FAULTS.with_label_values(&[role.as_str(), why]).inc();
}

/// A step of a chosen run that a slot could serve ran on `path`: `slot` or `job`.
pub fn path(path: &str) {
    PATHS.with_label_values(&[path]).inc();
}
