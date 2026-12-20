//! Whether the worker is alive (`/healthz`) and ready to claim jobs (`/readyz`), and why it started
//! (docs/operations.md, "Health").
//!
//! Liveness is the housekeeping loop: it stamps its progress at each step, every 15 seconds or so.
//! `/healthz` answers 503 when the last stamp is older than [`STALE`], or when one of the loops the
//! worker cannot do without panicked (`wait_for_stop`): housekeeping, the job loops, the room loop
//! and the library replay. A verification step, however long, stamps nothing here, so it never
//! makes the worker unhealthy. The job loops and the room loop stamp their own progress for the
//! metrics only. A side loop (metrics, registry, trust) that panics starts again after a backoff
//! ([`respawning`]); `/healthz` shows it without failing.
//!
//! Why a worker started comes from a file in its work root, which outlives a restart of the
//! container but not the pod: no file is a first start on this volume (a new pod), a file that
//! says the last worker was running is a worker that ended without shutting down (the
//! out-of-memory killer, SIGKILL, a crash), and a file that says it stopped names why.

use std::any::Any;
use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use futures::FutureExt;
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;

/// How long the housekeeping loop may go without a stamp before `/healthz` answers 503. Each of
/// its steps gives up after a minute, and signing runs in a task of its own (`app::housekeeping`).
pub const STALE: Duration = Duration::from_secs(300);

/// The file in `QED_WORK_ROOT` that says how the last worker on this volume ended.
pub const MARKER: &str = ".qed-worker.json";

/// Why a worker started, the label of `qed_worker_starts_total`.
pub const START_REASONS: [&str; 6] = [
    // No earlier worker on this work volume: a new pod (a release, an eviction, a preemption,
    // a node that went away).
    "first",
    // The earlier worker ended without shutting down: killed by the out-of-memory killer or
    // SIGKILL, or crashed.
    "killed",
    // The earlier worker stopped on SIGTERM or SIGINT and the container started again in the
    // same pod: most often the kubelet after a failed liveness probe.
    "signal",
    // The earlier worker stopped because one of its loops panicked.
    "loop_failed",
    // The earlier worker stopped on an error, at start-up or after.
    "error",
    // The file could not be read.
    "unknown",
];

/// The process's health, shared by both probes.
pub static HEALTH: LazyLock<Health> = LazyLock::new(Health::new);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Claims {
    WaitingForQuota,
    WaitingForPoll,
    Ready,
    Stopped,
}

pub struct Health {
    base: Instant,
    started: SystemTime,
    started_at: DateTime<Utc>,
    /// Milliseconds after `base` of the last housekeeping stamp.
    housekeeping_ms: AtomicU64,
    failed: Mutex<Option<String>>,
    /// The last poll of the queue, until a stop closes the gate for good.
    claims: Mutex<Claims>,
    /// The marker and its file; held while the file is written, never by `/healthz`.
    record: Mutex<Option<Record>>,
    /// What `/healthz` says of this start, set once by [`Health::begin`].
    shown: OnceLock<Shown>,
    /// Panics of side loops by loop, which `/healthz` shows.
    side_panics: Mutex<BTreeMap<&'static str, SidePanic>>,
}

struct Shown {
    worker: String,
    reason: &'static str,
    starts: u64,
}

#[derive(Debug, Clone, Serialize)]
struct SidePanic {
    count: u64,
    last: String,
    at: DateTime<Utc>,
}

/// How the worker that holds a work volume is doing, as [`MARKER`] keeps it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    /// `running` or `stopped`.
    pub state: String,
    pub worker: String,
    pub started_at: Option<DateTime<Utc>>,
    /// The last housekeeping pass of a running worker.
    #[serde(default)]
    pub alive_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub stopped_at: Option<DateTime<Utc>>,
    /// What stopped it: the signal, `loop_failed` or `error`.
    #[serde(default)]
    pub stop: Option<String>,
    /// Starts on this volume by reason, this one included.
    #[serde(default)]
    pub starts: BTreeMap<String, u64>,
}

struct Record {
    path: PathBuf,
    marker: Marker,
}

/// What [`Health::begin`] found and recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Start {
    pub reason: &'static str,
    pub previous: Option<Marker>,
    /// Starts on this volume by reason, this one included.
    pub starts: BTreeMap<String, u64>,
}

/// What `/healthz` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub healthy: bool,
    pub why: Option<String>,
    pub housekeeping_secs_ago: u64,
}

impl Default for Health {
    fn default() -> Self {
        Self::new()
    }
}

impl Health {
    /// Healthy, with a housekeeping stamp of now: start-up has [`STALE`] to reach housekeeping.
    pub fn new() -> Health {
        let started = SystemTime::now();
        Health {
            base: Instant::now(),
            started,
            started_at: DateTime::from(started),
            housekeeping_ms: AtomicU64::new(0),
            failed: Mutex::new(None),
            claims: Mutex::new(Claims::WaitingForQuota),
            record: Mutex::new(None),
            shown: OnceLock::new(),
            side_panics: Mutex::new(BTreeMap::new()),
        }
    }

    /// When the process started.
    pub fn started(&self) -> SystemTime {
        self.started
    }

    pub fn started_at(&self) -> DateTime<Utc> {
        self.started_at
    }

    /// The housekeeping loop made progress.
    pub fn housekeeping_done(&self) {
        self.stamp_at(Instant::now());
    }

    /// When housekeeping last made progress, or the process started.
    pub fn housekeeping_at(&self) -> Instant {
        self.base + Duration::from_millis(self.housekeeping_ms.load(Ordering::SeqCst))
    }

    fn stamp_at(&self, at: Instant) {
        let ms = at.saturating_duration_since(self.base).as_millis();
        self.housekeeping_ms
            .fetch_max(u64::try_from(ms).unwrap_or(u64::MAX), Ordering::SeqCst);
    }

    /// The side loop `name` panicked for `why`; it starts again, and the worker stays healthy.
    pub fn side_panicked(&self, name: &'static str, why: &str) {
        let mut panics = self.side_panics.lock().unwrap_or_else(|e| e.into_inner());
        let entry = panics.entry(name).or_insert_with(|| SidePanic {
            count: 0,
            last: String::new(),
            at: Utc::now(),
        });
        entry.count += 1;
        entry.last = why.to_string();
        entry.at = Utc::now();
    }

    /// Unhealthy from now on, for `why`: the worker stops. The first reason stays.
    pub fn fail(&self, why: String) {
        let mut failed = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        if failed.is_none() {
            *failed = Some(why);
        }
    }

    pub fn check(&self) -> Check {
        self.check_at(Instant::now())
    }

    /// A local worker has no quota to read. A Kubernetes worker must reach the cluster once
    /// before it can lease verify jobs or a release can retire its predecessor.
    pub(crate) fn quota_ready(&self) {
        let mut claims = self.claims.lock().unwrap_or_else(|e| e.into_inner());
        if *claims == Claims::WaitingForQuota {
            *claims = Claims::WaitingForPoll;
        }
    }

    /// A successful poll counts even when there was no job to take. A database error clears
    /// readiness until the next successful poll. A poll in flight at a stop cannot undo it.
    pub(crate) fn claim_result(&self, ok: bool) {
        let mut claims = self.claims.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*claims, Claims::WaitingForPoll | Claims::Ready) {
            *claims = if ok {
                Claims::Ready
            } else {
                Claims::WaitingForPoll
            };
        }
    }

    fn stop_claims(&self) {
        *self.claims.lock().unwrap_or_else(|e| e.into_inner()) = Claims::Stopped;
    }

    fn ready_at(&self, now: Instant) -> bool {
        self.check_at(now).healthy
            && *self.claims.lock().unwrap_or_else(|e| e.into_inner()) == Claims::Ready
    }

    fn check_at(&self, now: Instant) -> Check {
        let age = now.saturating_duration_since(self.housekeeping_at());
        let failed = self
            .failed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let why = if let Some(failed) = failed {
            Some(failed)
        } else if age > STALE {
            Some(format!(
                "housekeeping has not run for {} s; it runs every 15 s",
                age.as_secs()
            ))
        } else {
            None
        };
        Check {
            healthy: why.is_none(),
            why,
            housekeeping_secs_ago: age.as_secs(),
        }
    }

    /// Read how the last worker on `work_root` ended, and record that `worker` runs there now.
    /// The worker starts all the same when the file cannot be read (the reason is `unknown`) or
    /// written (the next start may give the wrong reason).
    pub fn begin(&self, work_root: &Path, worker: &str) -> Start {
        let path = work_root.join(MARKER);
        let previous = match std::fs::read(&path) {
            Ok(bytes) => Some(serde_json::from_slice::<Marker>(&bytes).ok()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "the worker's marker cannot be read");
                Some(None)
            }
        };
        let reason = match &previous {
            None => "first",
            Some(None) => "unknown",
            Some(Some(m)) => reason_after(m),
        };
        let mut starts = previous
            .clone()
            .flatten()
            .map(|m| m.starts)
            .unwrap_or_default();
        *starts.entry(reason.to_string()).or_default() += 1;
        let marker = Marker {
            state: "running".into(),
            worker: worker.into(),
            started_at: Some(self.started_at),
            alive_at: None,
            stopped_at: None,
            stop: None,
            starts: starts.clone(),
        };
        if let Err(e) = write_marker(&path, &marker) {
            tracing::warn!(path = %path.display(), error = %format!("{e:#}"),
                "the worker's marker cannot be written; the next start may give the wrong reason");
        }
        let _ = self.shown.set(Shown {
            worker: worker.into(),
            reason,
            starts: starts.values().sum(),
        });
        *self.record.lock().unwrap_or_else(|e| e.into_inner()) = Some(Record { path, marker });
        Start {
            reason,
            previous: previous.flatten(),
            starts,
        }
    }

    /// The worker is alive now: a later start that finds it running knows about when it ended.
    pub fn alive(&self) {
        self.update(|m| m.alive_at = Some(Utc::now()));
    }

    /// The worker stops for `stop`: a signal, `loop_failed` or `error`. Recorded when the stop
    /// begins, so that a worker killed at the end of its grace period still names the signal.
    pub fn stopped(&self, stop: &str) {
        self.stop_claims();
        self.update(|m| {
            m.state = "stopped".into();
            m.stopped_at = Some(Utc::now());
            m.stop = Some(stop.into());
        });
    }

    /// Change the marker and write it. The lock keeps writes in order; `/healthz` never takes it.
    fn update(&self, change: impl FnOnce(&mut Marker)) {
        let mut record = self.record.lock().unwrap_or_else(|e| e.into_inner());
        let Some(record) = record.as_mut() else {
            return;
        };
        change(&mut record.marker);
        if let Err(e) = write_marker(&record.path, &record.marker) {
            tracing::warn!(path = %record.path.display(), error = %format!("{e:#}"),
                "the worker's marker cannot be written");
        }
    }
}

/// Why a worker starts after the one `previous` describes.
fn reason_after(previous: &Marker) -> &'static str {
    match (previous.state.as_str(), previous.stop.as_deref()) {
        ("running", _) => "killed",
        ("stopped", Some("SIGTERM" | "SIGINT" | "CTRL_C_EVENT")) => "signal",
        ("stopped", Some("loop_failed")) => "loop_failed",
        ("stopped", Some("error")) => "error",
        _ => "unknown",
    }
}

/// Replace the marker whole, so that a reader never sees half of it.
fn write_marker(path: &Path, marker: &Marker) -> anyhow::Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(marker)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// The first task of `tasks` that panics, with what it said. Tasks that return, or are cancelled,
/// are left out; with no task left this waits for ever. A panic in a loop of the worker stops it,
/// which the kubelet then starts again: a worker without one of its loops would look alive and
/// do nothing.
pub async fn first_panic(tasks: &mut tokio::task::JoinSet<()>) -> String {
    loop {
        match tasks.join_next().await {
            Some(Err(e)) if e.is_panic() => return panic_message(&*e.into_panic()),
            Some(_) => {}
            None => std::future::pending().await,
        }
    }
}

/// The message a panic carried, when it is text.
pub fn panic_message(panic: &(dyn Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no message".into())
}

/// `/healthz` reports liveness. Only `/readyz` tells a rollout it can stop the previous worker.
pub fn router(health: &'static Health) -> axum::Router {
    use axum::http::StatusCode;
    use axum::routing::get;
    axum::Router::new()
        .route(
            "/readyz",
            get(move || async move {
                if health.ready_at(Instant::now()) {
                    StatusCode::OK
                } else {
                    StatusCode::SERVICE_UNAVAILABLE
                }
            }),
        )
        .route(
            "/healthz",
            get(move || async move {
                let check = health.check();
                let status = if check.healthy {
                    StatusCode::OK
                } else {
                    StatusCode::SERVICE_UNAVAILABLE
                };
                (status, axum::Json(health.body(&check)))
            }),
        )
}

impl Health {
    pub(crate) fn body(&self, check: &Check) -> serde_json::Value {
        let shown = self.shown.get();
        let side_panics = self
            .side_panics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        serde_json::json!({
            "status": if check.healthy { "ok" } else { "unhealthy" },
            "why": check.why,
            "housekeeping_secs_ago": check.housekeeping_secs_ago,
            "started_at": self.started_at,
            "worker": shown.map(|s| s.worker.as_str()),
            "start_reason": shown.map(|s| s.reason),
            "starts_on_this_volume": shown.map(|s| s.starts),
            "loop_panics": side_panics,
        })
    }
}

/// The worker's side loops, which start again after a panic ([`respawning`]): the label of
/// `qed_worker_task_panics_total` beside `job` and `loop`. `signing` is housekeeping's signing pass.
pub const SIDE_LOOPS: [&str; 6] = [
    "metrics",
    "registry-publication",
    "registry-retry",
    "trust",
    "cache-routes",
    "signing",
];

/// The first wait before a side loop that panicked starts again; it doubles up to
/// [`RESPAWN_MAX`].
pub const RESPAWN_FIRST: Duration = Duration::from_secs(10);
pub const RESPAWN_MAX: Duration = Duration::from_secs(600);

/// Run the side loop `name`, which `make` makes, until it returns. When it panics, log it, count it
/// (`qed_worker_task_panics_total{task=name}`), show it on `/healthz`, and make a new one after a
/// wait that doubles from [`RESPAWN_FIRST`] to [`RESPAWN_MAX`], or end at `stop`. The worker stays
/// healthy: metrics, publication and trust services are not what it is for, and a panic that
/// repeats there must not stop verification.
pub async fn respawning<F, Fut>(
    health: &'static Health,
    name: &'static str,
    stop: tokio::sync::watch::Receiver<bool>,
    make: F,
) where
    F: FnMut() -> Fut,
    Fut: Future<Output = ()>,
{
    respawning_after(health, name, stop, make, RESPAWN_FIRST, RESPAWN_MAX).await
}

async fn respawning_after<F, Fut>(
    health: &Health,
    name: &'static str,
    mut stop: tokio::sync::watch::Receiver<bool>,
    mut make: F,
    first: Duration,
    max: Duration,
) where
    F: FnMut() -> Fut,
    Fut: Future<Output = ()>,
{
    let mut wait = first;
    loop {
        let began = Instant::now();
        let Err(panic) = std::panic::AssertUnwindSafe(make()).catch_unwind().await else {
            return;
        };
        let why = panic_message(&*panic);
        // A loop that ran a long while before it panicked starts again soon.
        if began.elapsed() > max {
            wait = first;
        }
        crate::metrics::task_panicked(name);
        health.side_panicked(name, &why);
        tracing::error!(task = name, panic = %why, again_in_secs = wait.as_secs_f64(),
            "a side loop of the worker panicked; it starts again");
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            _ = stop.wait_for(|stopped| *stopped) => return,
        }
        wait = (wait * 2).min(max);
    }
}

/// Why the worker stops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// SIGTERM or SIGINT.
    Signal(&'static str),
    /// `qed-worker drain` found the queue empty.
    Drained,
    /// A loop the worker cannot do without panicked, with what it said.
    LoopFailed(String),
}

impl Stop {
    /// What the marker records as the stop.
    pub fn marker(&self) -> &'static str {
        match self {
            Stop::Signal(signal) => signal,
            Stop::Drained => "drained",
            Stop::LoopFailed(_) => "loop_failed",
        }
    }

    /// The process's exit status: 1 after a loop failed, for the kubelet to start it again.
    pub fn exit_code(&self) -> i32 {
        match self {
            Stop::LoopFailed(_) => 1,
            Stop::Signal(_) | Stop::Drained => 0,
        }
    }
}

/// Wait for what stops the worker: `signal`, `drained`, or a panic in `job_loops` (the job loops,
/// the room loop, the library replay) or `core` (housekeeping). After a panic `health` answers 503
/// from then on, and the caller stops the worker as on a signal. An error of `drained` is returned.
pub async fn wait_for_stop(
    health: &Health,
    signal: impl Future<Output = &'static str>,
    job_loops: &mut JoinSet<()>,
    core: &mut JoinSet<()>,
    drained: impl Future<Output = anyhow::Result<()>>,
) -> anyhow::Result<Stop> {
    let result = tokio::select! {
        biased;
        signal = signal => Ok(Stop::Signal(signal)),
        why = first_panic(job_loops) => Ok(Stop::LoopFailed(why)),
        why = first_panic(core) => Ok(Stop::LoopFailed(why)),
        result = drained => result.map(|()| Stop::Drained),
    };
    health.stop_claims();
    let stop = result?;
    if let Stop::LoopFailed(why) = &stop {
        crate::metrics::task_panicked("loop");
        let why = format!("a loop of the worker panicked: {why}");
        tracing::error!(%why, "the worker stops");
        health.fail(why);
    }
    Ok(stop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    async fn probe(app: &axum::Router, path: &str) -> axum::response::Response {
        app.clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    /// 503 only once housekeeping is more than five minutes late; a stamp makes it healthy again.
    #[test]
    fn healthz_fails_only_when_housekeeping_is_five_minutes_late() {
        let h = Health::new();
        let at = |secs: u64| h.base + Duration::from_secs(secs);
        h.quota_ready();
        h.claim_result(true);
        assert!(h.ready_at(at(300)));
        assert!(!h.ready_at(at(301)));
        assert!(h.check_at(at(0)).healthy);
        assert!(h.check_at(at(300)).healthy, "five minutes is not late yet");
        let late = h.check_at(at(301));
        assert!(!late.healthy);
        assert_eq!(late.housekeeping_secs_ago, 301);
        assert_eq!(
            late.why.as_deref(),
            Some("housekeeping has not run for 301 s; it runs every 15 s")
        );
        h.stamp_at(at(200));
        assert!(h.ready_at(at(301)));
        assert!(h.check_at(at(301)).healthy);
        assert!(h.check_at(at(500)).healthy);
        assert!(!h.check_at(at(501)).healthy);
        // A stamp never moves back.
        h.stamp_at(at(10));
        assert!(h.check_at(at(500)).healthy);
    }

    #[tokio::test]
    async fn readyz_needs_a_working_claim_loop_and_stays_off_while_jobs_drain() {
        let health: &'static Health = Box::leak(Box::new(Health::new()));
        let app = router(health);
        assert_eq!(probe(&app, "/healthz").await.status(), 200);
        assert_eq!(probe(&app, "/readyz").await.status(), 503);
        health.housekeeping_done();
        assert_eq!(probe(&app, "/readyz").await.status(), 503);
        // Polling for other work before the first quota read cannot retire a working predecessor.
        health.claim_result(true);
        assert_eq!(probe(&app, "/readyz").await.status(), 503);
        health.quota_ready();
        assert_eq!(probe(&app, "/readyz").await.status(), 503);
        health.claim_result(true);
        health.quota_ready();
        assert_eq!(probe(&app, "/readyz").await.status(), 200);
        health.claim_result(false);
        assert_eq!(probe(&app, "/readyz").await.status(), 503);
        assert_eq!(probe(&app, "/healthz").await.status(), 200);
        health.claim_result(true);
        assert_eq!(probe(&app, "/readyz").await.status(), 200);
        health.stopped("SIGTERM");
        // A claim sent before the signal may still come back successful.
        health.quota_ready();
        health.claim_result(true);
        health.housekeeping_done();
        assert_eq!(probe(&app, "/readyz").await.status(), 503);
        assert_eq!(probe(&app, "/healthz").await.status(), 200);
    }

    #[tokio::test]
    async fn both_a_drained_queue_and_a_drain_error_end_readiness() {
        for failed in [false, true] {
            let health = Health::new();
            health.quota_ready();
            health.claim_result(true);
            let result = wait_for_stop(
                &health,
                std::future::pending(),
                &mut JoinSet::new(),
                &mut JoinSet::new(),
                async {
                    anyhow::ensure!(!failed, "drain failed");
                    Ok(())
                },
            )
            .await;
            assert_eq!(result.is_err(), failed);
            assert!(!health.ready_at(Instant::now()));
        }
    }

    /// A failed loop makes the worker unhealthy at once, however fresh housekeeping is, and the
    /// first reason stays.
    #[test]
    fn a_failed_loop_makes_healthz_fail() {
        let h = Health::new();
        h.fail("the jobs-M loop panicked: boom".into());
        h.fail("a second reason".into());
        h.housekeeping_done();
        let check = h.check();
        assert!(!check.healthy);
        assert_eq!(check.why.as_deref(), Some("the jobs-M loop panicked: boom"));
    }

    /// Each way a worker can end gives the next start on the volume its reason, and the counts
    /// add up across starts.
    #[test]
    fn the_marker_says_why_each_worker_started() {
        let root = tempfile::tempdir().unwrap();
        let start = |worker: &str| {
            let h = Health::new();
            let s = h.begin(root.path(), worker);
            (h, s)
        };
        let (h1, s1) = start("w1");
        assert_eq!((s1.reason, s1.previous.is_none()), ("first", true));
        h1.alive();
        // No stop recorded: killed (the out-of-memory killer, SIGKILL, a crash).
        let (h2, s2) = start("w2");
        assert_eq!(s2.reason, "killed");
        let previous = s2.previous.unwrap();
        assert_eq!(previous.worker, "w1");
        assert!(previous.alive_at.is_some());
        assert_eq!(previous.started_at, Some(h1.started_at()));
        h2.stopped("SIGTERM");
        let (h3, s3) = start("w3");
        assert_eq!(s3.reason, "signal");
        h3.stopped("loop_failed");
        let (h4, s4) = start("w4");
        assert_eq!(s4.reason, "loop_failed");
        h4.stopped("error");
        let (_h5, s5) = start("w5");
        assert_eq!(s5.reason, "error");
        assert_eq!(
            s5.starts,
            BTreeMap::from(
                [
                    ("first", 1u64),
                    ("killed", 1),
                    ("signal", 1),
                    ("loop_failed", 1),
                    ("error", 1)
                ]
                .map(|(r, n)| (r.to_string(), n))
            )
        );
        std::fs::write(root.path().join(MARKER), "not json").unwrap();
        let (_h6, s6) = start("w6");
        assert_eq!(s6.reason, "unknown");
        let written: Marker =
            serde_json::from_slice(&std::fs::read(root.path().join(MARKER)).unwrap()).unwrap();
        assert_eq!(
            (written.state.as_str(), written.worker.as_str()),
            ("running", "w6")
        );
        assert_eq!(written.starts, BTreeMap::from([("unknown".to_string(), 1)]));
    }

    /// A work root the worker cannot write costs the reason of the next start, not this one.
    #[test]
    fn a_marker_that_cannot_be_written_does_not_stop_the_start() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("missing");
        let h = Health::new();
        assert_eq!(h.begin(&missing, "w").reason, "first");
        h.alive();
        h.stopped("SIGTERM");
        assert!(!missing.exists());
    }

    /// The first task that panics is named, with its message; tasks that return are left out,
    /// and with none left the wait does not end.
    #[tokio::test]
    async fn the_first_panic_of_a_set_of_loops_is_found() {
        let mut tasks = tokio::task::JoinSet::new();
        tasks.spawn(async {});
        tasks.spawn(std::future::pending());
        tasks.spawn(async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            panic!("the loop broke");
        });
        let found = tokio::time::timeout(Duration::from_secs(5), first_panic(&mut tasks)).await;
        assert_eq!(found.unwrap(), "the loop broke");
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        let none = tokio::time::timeout(Duration::from_millis(100), first_panic(&mut tasks)).await;
        assert!(none.is_err(), "an empty set has no panic");
    }

    /// `/healthz` answers 200 with when and why the worker started, and 503 with why it is not
    /// healthy.
    #[tokio::test]
    async fn healthz_says_when_and_why_the_worker_started() {
        let root = tempfile::tempdir().unwrap();
        let health: &'static Health = Box::leak(Box::new(Health::new()));
        health.begin(root.path(), "w");
        let app = router(health);
        let get = || async {
            let r = probe(&app, "/healthz").await;
            let status = r.status().as_u16();
            let body = axum::body::to_bytes(r.into_body(), 8192).await.unwrap();
            (
                status,
                serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            )
        };
        let (status, body) = get().await;
        assert_eq!(status, 200);
        assert_eq!(body["status"], "ok");
        assert_eq!(body["worker"], "w");
        assert_eq!(body["start_reason"], "first");
        assert_eq!(body["starts_on_this_volume"], 1);
        let started: DateTime<Utc> = body["started_at"].as_str().unwrap().parse().unwrap();
        assert_eq!(started, health.started_at());
        health.fail("the room loop panicked: boom".into());
        let (status, body) = get().await;
        assert_eq!(status, 503);
        assert_eq!(body["status"], "unhealthy");
        assert_eq!(body["why"], "the room loop panicked: boom");
    }

    /// A side loop that panics starts again after a wait that doubles, is counted and shown on
    /// `/healthz`, and leaves the worker healthy; one that returns is not started again.
    #[tokio::test]
    async fn a_side_loop_that_panics_starts_again_and_the_worker_stays_healthy() {
        let health = Health::new();
        let (_stop, stopped) = tokio::sync::watch::channel(false);
        let runs = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let before = crate::metrics::task_panics("trust");
        let started = Instant::now();
        let made = runs.clone();
        let respawned = respawning_after(
            &health,
            "trust",
            stopped,
            move || {
                let n = made.fetch_add(1, Ordering::SeqCst);
                async move {
                    if n < 2 {
                        panic!("trust service broke ({n})");
                    }
                }
            },
            Duration::from_millis(20),
            Duration::from_millis(30),
        );
        tokio::time::timeout(Duration::from_secs(5), respawned)
            .await
            .unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 3);
        assert!(
            started.elapsed() >= Duration::from_millis(50),
            "20 ms, then 30 ms"
        );
        assert!(crate::metrics::task_panics("trust") >= before + 2);
        let check = health.check();
        assert!(check.healthy);
        let body = health.body(&check);
        assert_eq!(body["status"], "ok");
        assert_eq!(body["loop_panics"]["trust"]["count"], 2);
        assert_eq!(
            body["loop_panics"]["trust"]["last"],
            "trust service broke (1)"
        );
    }

    /// A stop during the wait ends a side loop that keeps panicking.
    #[tokio::test]
    async fn a_stop_ends_the_wait_of_a_side_loop() {
        let health = Health::new();
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let respawned = respawning_after(
            &health,
            "metrics",
            stopped,
            || async { panic!("always") },
            Duration::from_secs(600),
            Duration::from_secs(600),
        );
        let stopper = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            stop.send(true).unwrap();
        };
        let (ended, ()) = tokio::join!(
            tokio::time::timeout(Duration::from_secs(5), respawned),
            stopper
        );
        assert!(ended.is_ok());
        assert!(health.check().healthy);
    }

    /// A panic in a loop the worker cannot do without makes `/healthz` answer 503 and stops the
    /// worker with exit status 1; a signal stops it with 0 and leaves it healthy.
    #[tokio::test]
    async fn a_core_loop_that_panics_stops_the_worker_with_status_1() {
        let health = Health::new();
        health.quota_ready();
        health.claim_result(true);
        let mut job_loops = JoinSet::new();
        job_loops.spawn(std::future::pending());
        let mut core = JoinSet::new();
        core.spawn(async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            panic!("housekeeping broke");
        });
        let stop = wait_for_stop(
            &health,
            std::future::pending(),
            &mut job_loops,
            &mut core,
            std::future::pending(),
        );
        let stop = tokio::time::timeout(Duration::from_secs(5), stop)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stop, Stop::LoopFailed("housekeeping broke".into()));
        assert!(!health.ready_at(Instant::now()));
        assert_eq!((stop.exit_code(), stop.marker()), (1, "loop_failed"));
        let check = health.check();
        assert!(!check.healthy);
        assert_eq!(
            check.why.as_deref(),
            Some("a loop of the worker panicked: housekeeping broke")
        );
        job_loops.abort_all();

        let health = Health::new();
        health.quota_ready();
        health.claim_result(true);
        let mut core = JoinSet::new();
        core.spawn(std::future::pending());
        let stop = wait_for_stop(
            &health,
            async { "SIGTERM" },
            &mut job_loops,
            &mut core,
            std::future::pending(),
        )
        .await
        .unwrap();
        assert_eq!((stop.exit_code(), stop.marker()), (0, "SIGTERM"));
        assert!(!health.ready_at(Instant::now()));
        assert!(health.check().healthy);
        core.abort_all();
    }

    /// A panic in a job loop, the room loop or the library replay stops the worker as one in
    /// housekeeping does.
    #[tokio::test]
    async fn a_job_loop_that_panics_stops_the_worker_with_status_1() {
        let health = Health::new();
        let mut job_loops = JoinSet::new();
        job_loops.spawn(async {});
        job_loops.spawn(async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            panic!("the jobs-M loop broke");
        });
        let mut core = JoinSet::new();
        core.spawn(std::future::pending());
        let stop = wait_for_stop(
            &health,
            std::future::pending(),
            &mut job_loops,
            &mut core,
            std::future::pending(),
        );
        let stop = tokio::time::timeout(Duration::from_secs(5), stop)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stop, Stop::LoopFailed("the jobs-M loop broke".into()));
        assert_eq!(stop.exit_code(), 1);
        assert!(!health.check().healthy);
        core.abort_all();
    }
}
