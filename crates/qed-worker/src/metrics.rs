//! Prometheus metrics, served at `/metrics` beside `/healthz`.

use std::sync::{LazyLock, Mutex, MutexGuard};

use prometheus::{
    Encoder, HistogramOpts, HistogramVec, IntCounter, IntCounterVec, IntGauge, IntGaugeVec, Opts,
    Registry, TextEncoder,
};
use qed_core::{
    db::{jobs, log},
    run::StepRecord,
};
use qed_verify::telemetry::{KubernetesStepTiming, StagingPhase};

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
static KUBERNETES_PHASE_SECONDS: LazyLock<HistogramVec> = LazyLock::new(|| {
    register(
        HistogramVec::new(
            HistogramOpts::new(
                "qed_kubernetes_phase_seconds",
                "Observed durations per Kubernetes step attempt, by the first announced verdict; some intervals overlap",
            )
            .buckets(vec![0.01, 0.1, 1.0, 5.0, 15.0, 60.0, 300.0, 1800.0, 3600.0]),
            &["kind", "verdict", "phase"],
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
static ELASTIC_BORROWED_CLAIMS: LazyLock<IntCounter> = LazyLock::new(|| {
    register(
        IntCounter::new(
            "qed_elastic_borrowed_claims_total",
            "Small verify leases that borrowed an idle class slot on this worker",
        )
        .expect("valid metric"),
    )
});
static ELASTIC_BORROWED_SLOTS: LazyLock<IntGauge> = LazyLock::new(|| {
    let gauge = register(
        IntGauge::new(
            "qed_elastic_borrowed_slots",
            "Running small jobs above their reservation across workers; -1 if not measured or disabled",
        ).expect("valid metric"),
    );
    gauge.set(-1);
    gauge
});

pub fn elastic_borrowed_claim() {
    ELASTIC_BORROWED_CLAIMS.inc();
}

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

static ROOM_WAITS: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register(
        IntCounterVec::new(
            Opts::new(
                "qed_room_waits_total",
                "Runs the cluster had no room for, by what happened to their job: queued again \
                 without using an attempt, or ended when the next backoff would exhaust the wait budget",
            ),
            &["outcome"],
        )
        .expect("valid metric"),
    )
});
static PAIR_GROUP_MEMBERS: LazyLock<IntCounter> = LazyLock::new(|| {
    register(
        IntCounter::new(
            "qed_pair_group_members_total",
            "Members that started in a pair group (ADR 0046); the share that ran again alone is \
             qed_pair_group_reruns_alone_total over this",
        )
        .expect("valid metric"),
    )
});
static PAIR_GROUP_RERUNS_ALONE: LazyLock<IntCounter> = LazyLock::new(|| {
    register(
        IntCounter::new(
            "qed_pair_group_reruns_alone_total",
            "Members of pair groups whose pair ran again alone because a batch sharing a sandbox \
             gave one of their commands no outcome of their own (ADR 0046)",
        )
        .expect("valid metric"),
    )
});
/// Why a batch pod gave its members no outcome ([`pair_group_batch_failed`]).
pub const BATCH_FAILURE_CAUSES: [&str; 7] = [
    "plan", "copy_in", "lost", "pod", "outputs", "copy_out", "report",
];
static PAIR_GROUP_BATCH_FAILURES: LazyLock<IntCounterVec> = LazyLock::new(|| {
    let counter = register(
        IntCounterVec::new(
            Opts::new(
                "qed_pair_group_batch_failures_total",
                "Batches of pair groups run in one Kubernetes pod that gave their members no \
                 outcome, so that each member's pair runs again alone (ADR 0046, decision 5), by \
                 cause: plan (refused before any Job), copy_in, lost (an earlier batch pod of \
                 the group may still run on its volume), pod (the pod did not succeed), \
                 outputs (the one copy back refused what the members wrote together, for example \
                 past QED_VERIFY_MAX_OUTPUT_BYTES), copy_out (the copy back failed otherwise) or \
                 report (the report or a log did not check out)",
            ),
            &["cause"],
        )
        .expect("valid metric"),
    );
    for cause in BATCH_FAILURE_CAUSES {
        counter.with_label_values(&[cause]);
    }
    counter
});
static WAITING_FOR_ROOM: LazyLock<IntGauge> = LazyLock::new(|| {
    register(
        IntGauge::new(
            "qed_jobs_waiting_for_room",
            "Queued jobs that wait for room: put back by a refusal, or ready verify jobs of a \
             class whose current reading has no room",
        )
        .expect("valid metric"),
    )
});
static LONGEST_WAIT_FOR_ROOM: LazyLock<IntGauge> = LazyLock::new(|| {
    register(
        IntGauge::new(
            "qed_jobs_waiting_for_room_longest_seconds",
            "The longest wait for room of those jobs as the limit counts it, in seconds: the \
             time refusals took, never the time a job spent queued",
        )
        .expect("valid metric"),
    )
});
static RUN_SLOTS: LazyLock<IntGauge> = LazyLock::new(|| {
    register(
        IntGauge::new(
            "qed_verify_run_slots",
            "Verify jobs that may run at once across workers: the least the quotas of the \
             verification namespace leave over the resources a run needs; -1 when not known, \
             and then leasing is not limited",
        )
        .expect("valid metric"),
    )
});
static RUN_SLOTS_BY_RESOURCE: LazyLock<IntGaugeVec> = LazyLock::new(|| {
    register(
        IntGaugeVec::new(
            Opts::new(
                "qed_verify_run_slots_by_resource",
                "Verify jobs the quota leaves room for, by quota resource",
            ),
            &["resource"],
        )
        .expect("valid metric"),
    )
});
static LEFT_BEHIND: LazyLock<IntGaugeVec> = LazyLock::new(|| {
    register(
        IntGaugeVec::new(
            Opts::new(
                "qed_verify_left_behind",
                "What the quota counts that no running run holds, by quota resource: claims and \
                 pods by number, memory in bytes, CPU in millicores",
            ),
            &["resource"],
        )
        .expect("valid metric"),
    )
});
static ROOM_HELD_OUTSIDE_QED: LazyLock<IntGauge> = LazyLock::new(|| {
    register(
        IntGauge::new(
            "qed_verify_room_held_outside_qed",
            "1 when the quotas of the verification namespace leave room for no run and no QED \
             verify job runs: something else holds the room, and verify jobs wait until it is \
             freed; 0 otherwise",
        )
        .expect("valid metric"),
    )
});
static ROOM_READ_AT: LazyLock<IntGauge> = LazyLock::new(|| {
    register(
        IntGauge::new(
            "qed_verify_room_read_timestamp_seconds",
            "Unix timestamp of the last time the worker read the quotas of the verification \
             namespace; 0 before the first",
        )
        .expect("valid metric"),
    )
});

static LEASE_BUDGET: LazyLock<IntGauge> = LazyLock::new(|| {
    let gauge = register(
        IntGauge::new(
            "qed_verify_lease_budget",
            "Verify jobs this worker may lease at once: qed_verify_run_slots less the run the \
             library replay keeps while roots are left; -1 when leasing is not limited",
        )
        .expect("valid metric"),
    );
    gauge.set(-1);
    gauge
});
static STARTED_AT: LazyLock<IntGauge> = LazyLock::new(|| {
    register(
        IntGauge::new(
            "qed_worker_start_time_seconds",
            "Unix timestamp of the start of this worker process",
        )
        .expect("valid metric"),
    )
});
static STARTS: LazyLock<IntCounterVec> = LazyLock::new(|| {
    let counter = register(
        IntCounterVec::new(
            Opts::new(
                "qed_worker_starts_total",
                "Starts of a worker on this pod's work volume, this one included, by why it \
                 started: first (a new pod), killed (the worker before ended without shutting \
                 down: the out-of-memory killer, SIGKILL, a crash), signal (it stopped on \
                 SIGTERM or SIGINT, most often after a failed liveness probe), loop_failed, \
                 error or unknown",
            ),
            &["reason"],
        )
        .expect("valid metric"),
    );
    for reason in crate::health::START_REASONS {
        counter.with_label_values(&[reason]);
    }
    counter
});
static LOOP_PROGRESS: LazyLock<IntGaugeVec> = LazyLock::new(|| {
    register(
        IntGaugeVec::new(
            Opts::new(
                "qed_worker_loop_progress_timestamp_seconds",
                "Unix timestamp of the last pass of each of the worker's loops: housekeeping, \
                 room, and jobs-<class> or jobs-elastic. A job loop with every slot busy \
                 still passes every 30 s",
            ),
            &["loop"],
        )
        .expect("valid metric"),
    )
});
static TASK_PANICS: LazyLock<IntCounterVec> = LazyLock::new(|| {
    let counter = register(
        IntCounterVec::new(
            Opts::new(
                "qed_worker_task_panics_total",
                "Tasks of the worker that panicked, by task: job (the job is recorded as \
                 failed and tried again), loop (a loop the worker cannot do without; the worker \
                 stops), or a side loop that starts again after a backoff: metrics, \
                 registry-publication, registry-retry, trust, cache-routes or signing",
            ),
            &["task"],
        )
        .expect("valid metric"),
    );
    for task in ["job", "loop"].into_iter().chain(crate::health::SIDE_LOOPS) {
        counter.with_label_values(&[task]);
    }
    counter
});
static RESIDENT: LazyLock<IntGaugeVec> = LazyLock::new(|| {
    register(
        IntGaugeVec::new(
            Opts::new(
                "qed_worker_resident_memory_bytes",
                "Resident memory of the worker process, from /proc/self/status: now (VmRSS) \
                 and its peak (VmHWM)",
            ),
            &["at"],
        )
        .expect("valid metric"),
    )
});

/// The leasing budget the room loop sends the job loops; `None` when leasing is not limited.
pub fn lease_budget(budget: Option<i64>) {
    LEASE_BUDGET.set(budget.unwrap_or(-1));
}

/// This worker started at `unix_seconds`, after `starts` starts on its work volume by reason.
pub fn worker_started(unix_seconds: i64, starts: &std::collections::BTreeMap<String, u64>) {
    STARTED_AT.set(unix_seconds);
    for (reason, n) in starts {
        let counter = STARTS.with_label_values(&[reason.as_str()]);
        counter.inc_by(n.saturating_sub(counter.get()));
    }
}

/// The loop `name` made a pass.
pub fn loop_progress(name: &str) {
    LOOP_PROGRESS
        .with_label_values(&[name])
        .set(chrono::Utc::now().timestamp());
}

/// A task of the worker panicked: `job` or `loop`.
pub fn task_panicked(task: &str) {
    TASK_PANICS.with_label_values(&[task]).inc();
}

#[cfg(test)]
pub(crate) fn task_panics(task: &str) -> u64 {
    TASK_PANICS.with_label_values(&[task]).get()
}

/// `VmRSS` and `VmHWM` of `/proc/self/status`, in bytes; absent fields are `None`.
fn resident_memory(status: &str) -> (Option<i64>, Option<i64>) {
    let field = |name: &str| {
        status.lines().find_map(|line| {
            let rest = line.strip_prefix(name)?.strip_prefix(':')?;
            let kib: i64 = rest.trim().strip_suffix("kB")?.trim().parse().ok()?;
            kib.checked_mul(1024)
        })
    };
    (field("VmRSS"), field("VmHWM"))
}

fn refresh_resident_memory() {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return;
    };
    let (now, peak) = resident_memory(&status);
    for (at, bytes) in [("now", now), ("peak", peak)] {
        if let Some(bytes) = bytes {
            RESIDENT.with_label_values(&[at]).set(bytes);
        }
    }
}

/// The phases and causes of [`STAGING_FAILURES`], each exposed at zero from start-up so that an
/// alert sees the first failure.
const STAGING_PHASES: [StagingPhase; 4] = [
    StagingPhase::Prestage,
    StagingPhase::ReaderPrestage,
    StagingPhase::In,
    StagingPhase::Out,
];
const STAGING_CAUSES: [&str; 5] = ["storage", "outputs", "volume", "collector", "other"];

static STAGING_FAILURES: LazyLock<IntCounterVec> = LazyLock::new(|| {
    let counter = register(
        IntCounterVec::new(
            Opts::new(
                "qed_verify_staging_failures_total",
                "Copies of a Kubernetes step's files to or from its volume that did not complete \
                 and faulted the step, by phase and cause: storage (a request to the staging \
                 bucket failed, the worker's or the collect Job's), outputs (what the step left \
                 cannot be archived: a name that is not UTF-8, a file over the limit), volume (the \
                 collect Job could not read or write the volume), collector (the collect Job did \
                 not start, did not finish or failed otherwise) or other. A submitted file can \
                 cause outputs and volume; only storage says the bucket is unwell",
            ),
            &["phase", "cause"],
        )
        .expect("valid metric"),
    );
    for phase in STAGING_PHASES {
        for cause in STAGING_CAUSES {
            counter.with_label_values(&[staging_phase(phase), cause]);
        }
    }
    counter
});

fn staging_phase(phase: StagingPhase) -> &'static str {
    match phase {
        StagingPhase::Prestage => "prestage",
        StagingPhase::ReaderPrestage => "reader_prestage",
        StagingPhase::In => "in",
        StagingPhase::Out => "out",
    }
}

/// A copy to or from a run's volume that did not complete. Its step is a fault.
pub fn staging_failed(phase: StagingPhase, cause: &'static str) {
    STAGING_FAILURES
        .with_label_values(&[staging_phase(phase), cause])
        .inc();
}

#[cfg(test)]
pub(crate) fn staging_failures(phase: &str, cause: &str) -> u64 {
    STAGING_FAILURES.with_label_values(&[phase, cause]).get()
}

static RUNS_TAKEN_UP: LazyLock<IntCounterVec> = LazyLock::new(|| {
    let counter = register(
        IntCounterVec::new(
            Opts::new(
                "qed_runs_taken_up_total",
                "Runs a stopped worker suspended, by what became of them (ADR 0053): resumed by \
                 the next worker under the same run id, abandoned when claimed (too late, another \
                 environment, inputs that changed, or step Jobs that could not be read), or \
                 expired (abandoned by housekeeping after QED_ADOPT_SECS)",
            ),
            &["outcome"],
        )
        .expect("valid metric"),
    );
    for outcome in ["resumed", "abandoned", "expired"] {
        counter.with_label_values(&[outcome]);
    }
    counter
});

/// Suspended runs that were resumed, abandoned at their claim, or expired.
pub fn runs_taken_up(outcome: &'static str, n: u64) {
    RUNS_TAKEN_UP.with_label_values(&[outcome]).inc_by(n);
}

static STEPS_ADOPTED: LazyLock<IntCounterVec> = LazyLock::new(|| {
    let counter = register(
        IntCounterVec::new(
            Opts::new(
                "qed_step_attempts_adopted_total",
                "Step attempts a resumed run took from an earlier worker instead of running them \
                 again (ADR 0053), by source: journal (the attempt had ended and its outputs were \
                 checked) or job (its step Job was still in the cluster); and orphans, step Jobs \
                 of a resumed run that no step matched and that were deleted",
            ),
            &["from"],
        )
        .expect("valid metric"),
    );
    for from in ["journal", "job", "orphan"] {
        counter.with_label_values(&[from]);
    }
    counter
});

/// A step attempt taken from the journal or an adopted Job, or an orphan deleted.
pub fn step_adopted(from: &'static str) {
    STEPS_ADOPTED.with_label_values(&[from]).inc();
}

#[cfg(test)]
pub(crate) fn steps_adopted(from: &str) -> u64 {
    STEPS_ADOPTED.with_label_values(&[from]).get()
}

static LIBRARY_REPLAY_ROOTS: LazyLock<IntGaugeVec> = LazyLock::new(|| {
    register(
        IntGaugeVec::new(
            Opts::new(
                "qed_library_replay_roots",
                "Roots of the library replay QED_LIBRARY_REPLAY names, by state: pass, fail, \
                 fault, running, waiting, or planned (no row yet)",
            ),
            &["environment", "state"],
        )
        .expect("valid metric"),
    )
});
static LIBRARY_REPLAY_SET: LazyLock<IntGaugeVec> = LazyLock::new(|| {
    register(
        IntGaugeVec::new(
            Opts::new(
                "qed_library_replay_set",
                "1 when a replay set covers the library image, so its runs can be listed",
            ),
            &["environment"],
        )
        .expect("valid metric"),
    )
});
static FAST_PATH_INACTIVE: LazyLock<IntGaugeVec> = LazyLock::new(|| {
    register(
        IntGaugeVec::new(
            Opts::new(
                "qed_fast_path_inactive",
                "1 for each configured fast path setting that the worker's own pins keep from every run",
            ),
            &["setting", "reason"],
        )
        .expect("valid metric"),
    )
});

/// Set once at start-up from the configuration and the bound pins (ADR 0047).
pub fn fast_path_inactive(inactive: &[crate::config::InactiveSetting]) {
    FAST_PATH_INACTIVE.reset();
    for s in inactive {
        FAST_PATH_INACTIVE
            .with_label_values(&[s.setting, s.reason])
            .set(1);
    }
}

/// Define every metric. Called once at start-up, so that a bad definition stops the worker there
/// rather than at its first run.
pub fn init() {
    LazyLock::force(&RUNS);
    LazyLock::force(&RUNS_TAKEN_UP);
    LazyLock::force(&STEPS_ADOPTED);
    LazyLock::force(&RUN_SECONDS);
    LazyLock::force(&STEP_SECONDS);
    LazyLock::force(&KUBERNETES_PHASE_SECONDS);
    LazyLock::force(&JOBS);
    LazyLock::force(&ELASTIC_BORROWED_CLAIMS);
    LazyLock::force(&ELASTIC_BORROWED_SLOTS);
    LazyLock::force(&OLDEST_QUEUED);
    LazyLock::force(&SNAPSHOT_AT);
    LazyLock::force(&HEAD);
    LazyLock::force(&HEAD_SIGNED_AT);
    LazyLock::force(&OLDEST_UNSIGNED_AT);
    LazyLock::force(&OLDEST_UNANCHORED_AT);
    LazyLock::force(&MODULES);
    LazyLock::force(&MODULES_RECORDED);
    LazyLock::force(&MODULE_REBUILDS);
    LazyLock::force(&ROOM_WAITS);
    LazyLock::force(&PAIR_GROUP_RERUNS_ALONE);
    LazyLock::force(&PAIR_GROUP_MEMBERS);
    LazyLock::force(&WAITING_FOR_ROOM);
    LazyLock::force(&LONGEST_WAIT_FOR_ROOM);
    LazyLock::force(&RUN_SLOTS);
    LazyLock::force(&RUN_SLOTS_BY_RESOURCE);
    LazyLock::force(&LEFT_BEHIND);
    LazyLock::force(&ROOM_READ_AT);
    LazyLock::force(&ROOM_HELD_OUTSIDE_QED);
    LazyLock::force(&STAGING_FAILURES);
    LazyLock::force(&FAST_PATH_INACTIVE);
    // Every result exists from start-up, so an alert on faults sees a zero before the first one.
    for result in ["confirmed", "refused", "fault"] {
        PUBLICATION_SOURCE_CHECKS.with_label_values(&[result]);
    }
    LazyLock::force(&PUBLICATION_ITEMS);
    LazyLock::force(&LIBRARY_REPLAY_ROOTS);
    LazyLock::force(&LIBRARY_REPLAY_SET);
    LazyLock::force(&LEASE_BUDGET);
    LazyLock::force(&STARTED_AT);
    LazyLock::force(&STARTS);
    LazyLock::force(&LOOP_PROGRESS);
    LazyLock::force(&TASK_PANICS);
    LazyLock::force(&RESIDENT);
}

/// How many roots of the replay of `environment` are in each state, and whether a set covers it.
pub fn library_replay(environment: &str, states: &[(&str, i64)], set: bool) {
    let _guard = lock_snapshot();
    for state in ["pass", "fail", "fault", "running", "waiting", "planned"] {
        let n = states
            .iter()
            .filter(|(s, _)| *s == state)
            .map(|(_, n)| n)
            .sum();
        LIBRARY_REPLAY_ROOTS
            .with_label_values(&[environment, state])
            .set(n);
    }
    LIBRARY_REPLAY_SET
        .with_label_values(&[environment])
        .set(i64::from(set));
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

/// A run the cluster had no room for: its job was `queued` again or `ended`.
pub fn room_wait(outcome: &str) {
    room_waits(outcome, 1);
}

/// `n` members start in a pair group (ADR 0046).
pub fn pair_group_members(n: u64) {
    PAIR_GROUP_MEMBERS.inc_by(n);
}

/// A member of a pair group runs again alone (ADR 0046, decision 5).
pub fn pair_group_reruns_alone() {
    PAIR_GROUP_RERUNS_ALONE.inc();
}

/// A batch pod gave its members no outcome, for `cause`, one of [`BATCH_FAILURE_CAUSES`].
pub fn pair_group_batch_failed(cause: &'static str) {
    PAIR_GROUP_BATCH_FAILURES.with_label_values(&[cause]).inc();
}

/// `n` jobs that waited for room were `queued` again or `ended`.
pub fn room_waits(outcome: &str, n: u64) {
    ROOM_WAITS.with_label_values(&[outcome]).inc_by(n);
}

/// What the quotas leave for runs, or `None` when the worker cannot tell.
pub fn room(room: Option<&crate::room::Room>) {
    let _guard = lock_snapshot();
    RUN_SLOTS_BY_RESOURCE.reset();
    LEFT_BEHIND.reset();
    let Some(room) = room else {
        RUN_SLOTS.set(-1);
        return;
    };
    RUN_SLOTS.set(i64::from(room.runs));
    for (resource, r) in &room.by_resource {
        RUN_SLOTS_BY_RESOURCE
            .with_label_values(&[resource.as_str()])
            .set(i64::from(r.runs));
        LEFT_BEHIND
            .with_label_values(&[resource.as_str()])
            .set(r.left_behind);
    }
}

/// Whether the quotas leave room for no run while no QED verify job runs.
pub fn room_held_outside_qed(held: bool) {
    ROOM_HELD_OUTSIDE_QED.set(i64::from(held));
}

/// The worker read the quotas at `unix_seconds`.
pub fn room_read(unix_seconds: i64) {
    ROOM_READ_AT.set(unix_seconds);
}

static PUBLICATION_SOURCE_CHECKS: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register(
        IntCounterVec::new(
            Opts::new(
                "qed_publication_source_checks_total",
                "Checks of a public repository at a commit for publication, by result: confirmed, refused or fault",
            ),
            &["result"],
        )
        .expect("valid metric"),
    )
});
static PUBLICATION_ITEMS: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register(
        IntCounterVec::new(
            Opts::new(
                "qed_publication_items_total",
                "Batch items the worker decided for publication, by the state it gave them",
            ),
            &["state"],
        )
        .expect("valid metric"),
    )
});

/// A publication source check ended: `confirmed`, `refused` or `fault`.
pub fn publication_source_checked(result: &str) {
    PUBLICATION_SOURCE_CHECKS.with_label_values(&[result]).inc();
}

/// The worker moved `n` items to `state` (`published`, `source_refused`, `waiting`,
/// `not_listable`, `withdrawn`).
pub fn publication_items(state: &str, n: usize) {
    PUBLICATION_ITEMS
        .with_label_values(&[state])
        .inc_by(n as u64);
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
    if let Some(timing) = s.outputs.get("kubernetes_timing")
        && let Ok(timing) = serde_json::from_value::<KubernetesStepTiming>(timing.clone())
    {
        observe_kubernetes_timings(&kind, s.verdict.as_str(), &timing);
    }
}

fn observe_kubernetes_timings(kind: &str, verdict: &str, timing: &KubernetesStepTiming) {
    for attempt in &timing.attempts {
        for (phase, ms) in attempt.phase_samples() {
            if let Some(ms) = ms {
                KUBERNETES_PHASE_SECONDS
                    .with_label_values(&[kind, verdict, phase])
                    .observe(ms as f64 / 1000.0);
            }
        }
    }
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

fn set_room_waits(waits: &jobs::RoomWaits) {
    WAITING_FOR_ROOM.set(waits.waiting);
    LONGEST_WAIT_FOR_ROOM.set(waits.longest_seconds);
}

pub async fn refresh(
    pool: &sqlx::PgPool,
    classes: &[String],
    elastic: Option<&jobs::ElasticClasses>,
) -> Result<(), sqlx::Error> {
    // Use the start of the successful read so a slow query never makes old data look newer.
    let snapshot_at = chrono::Utc::now().timestamp();
    let borrowed = async {
        match elastic {
            Some(policy) => policy.borrowed_slots(pool).await,
            None => Ok(-1),
        }
    };
    let (groups, head, waits, borrowed) = tokio::try_join!(
        jobs::metric_groups(pool, classes),
        log::head_metrics(pool),
        jobs::room_waits(pool, classes),
        borrowed,
    )?;
    // Scrapes see either the previous snapshot or the replacement, including removed labels.
    let _guard = lock_snapshot();
    set_queue(&groups, snapshot_at);
    set_head(&head);
    set_room_waits(&waits);
    ELASTIC_BORROWED_SLOTS.set(borrowed);
    Ok(())
}

pub fn render() -> String {
    refresh_resident_memory();
    let _guard = lock_snapshot();
    let mut buf = Vec::new();
    let _ = TextEncoder::new().encode(&REGISTRY.gather(), &mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

/// Serve `/metrics` and the worker's `/healthz` (`crate::health`) on `addr`.
pub async fn serve(addr: String, health: &'static crate::health::Health) -> anyhow::Result<()> {
    use axum::routing::get;
    init();
    let app = crate::health::router(health).route("/metrics", get(|| async { render() }));
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

/// Serve the worker's `/healthz` (`crate::health`) alone on `addr`, the port the kubelet probes.
pub async fn serve_worker_health(
    addr: String,
    health: &'static crate::health::Health,
) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, crate::health::router(health)).await?;
    Ok(())
}

/// Serve `/healthz` alone on `addr`, always `ok`: the signer's, which has no loop to watch.
pub async fn serve_health(addr: String) -> anyhow::Result<()> {
    use axum::{Router, routing::get};
    let app = Router::new().route("/healthz", get(|| async { "ok" }));
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

static REGISTRY_CAPTURE_OUTCOMES: LazyLock<IntCounterVec> = LazyLock::new(|| {
    let counter = register(
        IntCounterVec::new(
            Opts::new(
                "qed_registry_capture_outcomes_total",
                "Public registry capture recovery outcomes",
            ),
            &["outcome"],
        )
        .expect("valid metric"),
    );
    for outcome in [
        "ledger_fault",
        "capture_fault",
        "refused",
        "storage_fault",
        "captured",
        "recapture_queued",
        "recovered",
        "exhausted",
        "ineligible",
    ] {
        counter.with_label_values(&[outcome]);
    }
    counter
});

pub(crate) fn registry_capture_outcome(outcome: &'static str, n: u32) {
    REGISTRY_CAPTURE_OUTCOMES
        .with_label_values(&[outcome])
        .inc_by(u64::from(n));
}

pub(crate) fn init_registry_capture_outcomes() {
    LazyLock::force(&REGISTRY_CAPTURE_OUTCOMES);
}

#[cfg(test)]
mod tests {
    /// The worker's own series are there from the start, before anything sets them.
    #[test]
    fn worker_health_metrics_are_exposed_from_startup() {
        super::init();
        let text = super::render();
        for series in [
            "qed_verify_lease_budget ",
            "qed_worker_start_time_seconds ",
            "qed_worker_starts_total{reason=\"first\"} ",
            "qed_worker_starts_total{reason=\"unknown\"} ",
            "qed_worker_task_panics_total{task=\"job\"} ",
            "qed_worker_task_panics_total{task=\"loop\"} ",
        ] {
            assert!(text.contains(series), "{series} missing from\n{text}");
        }
    }

    /// The counts of starts come from the work volume's marker: each start sets them to what the
    /// marker counts, never lower.
    #[test]
    fn worker_starts_are_counted_by_reason() {
        let starts = |pairs: &[(&str, u64)]| {
            pairs
                .iter()
                .map(|(r, n)| (r.to_string(), *n))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        super::worker_started(1_797_000_000, &starts(&[("killed", 3), ("signal", 1)]));
        super::worker_started(1_797_000_000, &starts(&[("killed", 3), ("signal", 1)]));
        let text = super::render();
        assert!(
            text.contains("qed_worker_starts_total{reason=\"killed\"} 3"),
            "{text}"
        );
        assert!(
            text.contains("qed_worker_starts_total{reason=\"signal\"} 1"),
            "{text}"
        );
        assert!(
            text.contains("qed_worker_start_time_seconds 1797000000"),
            "{text}"
        );
    }

    /// Resident memory comes from /proc/self/status, in kB.
    #[test]
    fn resident_memory_is_read_from_proc_status() {
        let status = "Name:\tqed-worker\nVmHWM:\t 1572864 kB\nVmRSS:\t  524288 kB\nThreads:\t9\n";
        assert_eq!(
            super::resident_memory(status),
            (Some(512 << 20), Some(1536 << 20))
        );
        assert_eq!(super::resident_memory("Name:\tx\n"), (None, None));
        assert_eq!(super::resident_memory("VmRSS:\tlots kB\n"), (None, None));
    }

    #[test]
    fn publication_metrics_are_exposed_from_startup() {
        super::init();
        super::publication_source_checked("refused");
        super::publication_items("published", 3);
        let text = super::render();
        assert!(text.contains("qed_publication_source_checks_total{result=\"fault\"} 0"));
        assert!(text.contains("qed_publication_source_checks_total{result=\"refused\"} 1"));
        assert!(text.contains("qed_publication_items_total{state=\"published\"} 3"));
    }

    #[test]
    fn capture_outcomes_are_exposed_from_startup() {
        super::init_registry_capture_outcomes();
        super::registry_capture_outcome("storage_fault", 1);
        let text = super::render();
        assert!(text.contains("qed_registry_capture_outcomes_total{outcome=\"storage_fault\"} 1"));
        assert!(text.contains("qed_registry_capture_outcomes_total{outcome=\"exhausted\"} 0"));
    }

    #[test]
    fn staging_failures_are_exposed_from_startup() {
        super::init();
        let text = super::render();
        for phase in ["prestage", "reader_prestage", "in", "out"] {
            for cause in ["storage", "outputs", "volume", "collector", "other"] {
                assert!(
                    text.lines().any(|l| {
                        l.starts_with("qed_verify_staging_failures_total{")
                            && l.contains(&format!("phase=\"{phase}\""))
                            && l.contains(&format!("cause=\"{cause}\""))
                    }),
                    "{phase} {cause}"
                );
            }
        }
    }

    #[test]
    fn inactive_fast_path_settings_are_exported_for_an_alert() {
        use crate::config::InactiveSetting;
        let series = "qed_fast_path_inactive{reason=\"verifier_mismatch\",setting=\"QED_COMPARATOR_DERIVE_CANARY\"} 1";
        super::fast_path_inactive(&[InactiveSetting {
            setting: "QED_COMPARATOR_DERIVE_CANARY",
            reason: "verifier_mismatch",
        }]);
        assert!(super::render().contains(series), "{}", super::render());
        super::fast_path_inactive(&[]);
        assert!(!super::render().contains("qed_fast_path_inactive{"));
    }

    #[test]
    fn kubernetes_phase_histogram_observes_attempts_but_not_missing_samples() {
        use qed_verify::telemetry::{KubernetesAttemptTiming, KubernetesStepTiming};
        let timing = KubernetesStepTiming {
            attempts: vec![
                KubernetesAttemptTiming {
                    job_elapsed_ms: Some(3000),
                    container_wall_ms: None,
                    ..Default::default()
                },
                KubernetesAttemptTiming {
                    job_elapsed_ms: Some(500),
                    container_wall_ms: Some(0),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        // Use an isolated label set so other tests recording step metrics do not affect counts.
        super::observe_kubernetes_timings("timing-test", "ok", &timing);
        let job = super::KUBERNETES_PHASE_SECONDS.with_label_values(&["timing-test", "ok", "job"]);
        let container = super::KUBERNETES_PHASE_SECONDS.with_label_values(&[
            "timing-test",
            "ok",
            "container_wall",
        ]);
        assert_eq!(job.get_sample_count(), 2);
        assert_eq!(job.get_sample_sum(), 3.5);
        assert_eq!(container.get_sample_count(), 1);
        assert_eq!(container.get_sample_sum(), 0.0);
    }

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
        super::room_wait("queued");
        super::pair_group_reruns_alone();
        super::pair_group_members(3);
        super::pair_group_batch_failed("outputs");
        let claims = crate::room::ResourceRoom {
            hard: 8,
            left_behind: 7,
            need: 1,
            runs: 1,
        };
        super::room(Some(&crate::room::Room {
            runs: 1,
            by_resource: [("persistentvolumeclaims".to_string(), claims)].into(),
        }));
        super::room_read(1_767_456_020);
        super::room_held_outside_qed(true);
        {
            let _guard = super::lock_snapshot();
            super::set_room_waits(&super::jobs::RoomWaits {
                waiting: 76,
                longest_seconds: 246,
            });
        }
        let text = super::render();
        assert!(text.contains("qed_room_waits_total{outcome=\"queued\"} 1"));
        assert!(text.contains("qed_pair_group_reruns_alone_total 1"));
        assert!(text.contains("qed_pair_group_members_total 3"));
        assert!(text.contains("qed_pair_group_batch_failures_total{cause=\"outputs\"} 1"));
        // Every cause is exposed from the start; other tests of this process may count some.
        assert!(text.contains("qed_pair_group_batch_failures_total{cause=\"report\"}"));
        assert!(text.contains("qed_jobs_waiting_for_room 76"));
        assert!(text.contains("qed_jobs_waiting_for_room_longest_seconds 246"));
        assert!(text.contains("qed_verify_run_slots 1"));
        assert!(
            text.contains(
                "qed_verify_run_slots_by_resource{resource=\"persistentvolumeclaims\"} 1"
            )
        );
        assert!(text.contains("qed_verify_left_behind{resource=\"persistentvolumeclaims\"} 7"));
        assert!(text.contains("qed_verify_room_read_timestamp_seconds 1767456020"));
        assert!(text.contains("qed_verify_room_held_outside_qed 1"));
        super::room(None);
        let unknown = super::render();
        assert!(unknown.contains("qed_verify_run_slots -1"));
        assert!(!unknown.contains("qed_verify_left_behind{"));
        // Other tests in this process run verifications too (`input_cache::tests`), so the
        // counters of runs and modules are at least what this test added.
        let at_least = |sample: &str, n: u64| {
            let value = text
                .lines()
                .find_map(|l| l.strip_prefix(sample)?.strip_prefix(' '))
                .and_then(|v| v.parse::<u64>().ok());
            assert!(value >= Some(n), "{sample}: {value:?}");
        };
        at_least("qed_runs_total{result=\"pass\"}", 1);
        at_least("qed_module_reuse_total{outcome=\"reused\"}", 1);
        at_least("qed_modules_recorded_total{visibility=\"public\"}", 2);
        at_least("qed_module_rebuilds_total{bytes=\"different\"}", 1);
        assert!(text.contains("qed_log_head_seq 3"));
        assert!(text.contains("qed_log_head_signed_timestamp_seconds 1767456000"));
        assert!(text.contains("qed_log_oldest_unsigned_timestamp_seconds 1767456005"));
        assert!(text.contains("qed_log_oldest_unanchored_timestamp_seconds 1767456001"));
        assert!(text.contains("qed_jobs{kind=\"verify\",state=\"queued\"} 2"));
        assert!(text.contains("qed_queue_oldest_queued_seconds 90"));
        assert!(text.contains("qed_queue_snapshot_unixtime_seconds 1767456010"));

        let pool = sqlx::PgPool::connect_lazy("postgresql://localhost/qed").unwrap();
        pool.close().await;
        assert!(super::refresh(&pool, &["S".into()], None).await.is_err());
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
