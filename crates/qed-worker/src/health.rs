//! Whether the worker is alive, for `/healthz`, and why it started (docs/operations.md, "Health").
//!
//! Liveness is the housekeeping loop: it stamps its progress at each step, every 15 seconds or so.
//! `/healthz` answers 503 when the last stamp is older than [`STALE`], or when a loop of the worker
//! panicked. A verification step, however long, stamps nothing here, so it never makes the worker
//! unhealthy. The job loops and the room loop stamp their own progress for the metrics only.
//!
//! Why a worker started comes from a file in its work root, which outlives a restart of the
//! container but not the pod: no file is a first start on this volume (a new pod), a file that
//! says the last worker was running is a worker that ended without shutting down (the
//! out-of-memory killer, SIGKILL, a crash), and a file that says it stopped names why.

use std::any::Any;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// How long the housekeeping loop may go without a stamp before `/healthz` answers 503. Each of
/// its steps but signing gives up after a minute (`app::housekeeping`).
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

/// The process's health; `/healthz` serves it.
pub static HEALTH: LazyLock<Health> = LazyLock::new(Health::new);

pub struct Health {
    base: Instant,
    started: SystemTime,
    started_at: DateTime<Utc>,
    /// Milliseconds after `base` of the last housekeeping stamp.
    housekeeping_ms: AtomicU64,
    failed: Mutex<Option<String>>,
    record: Mutex<Option<Record>>,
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
    reason: &'static str,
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
            record: Mutex::new(None),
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
        *self.record.lock().unwrap_or_else(|e| e.into_inner()) = Some(Record {
            path,
            marker,
            reason,
        });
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
        self.update(|m| {
            m.state = "stopped".into();
            m.stopped_at = Some(Utc::now());
            m.stop = Some(stop.into());
        });
    }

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

/// `/healthz`: 200 and what the worker is, or 503 and why not.
pub fn router(health: &'static Health) -> axum::Router {
    use axum::http::StatusCode;
    use axum::routing::get;
    axum::Router::new().route(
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
    fn body(&self, check: &Check) -> serde_json::Value {
        let record = self.record.lock().unwrap_or_else(|e| e.into_inner());
        let record = record.as_ref();
        serde_json::json!({
            "status": if check.healthy { "ok" } else { "unhealthy" },
            "why": check.why,
            "housekeeping_secs_ago": check.housekeeping_secs_ago,
            "started_at": self.started_at,
            "worker": record.map(|r| r.marker.worker.as_str()),
            "start_reason": record.map(|r| r.reason),
            "starts_on_this_volume": record.map(|r| r.marker.starts.values().sum::<u64>()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 503 only once housekeeping is more than five minutes late; a stamp makes it healthy again.
    #[test]
    fn healthz_fails_only_when_housekeeping_is_five_minutes_late() {
        let h = Health::new();
        let at = |secs: u64| h.base + Duration::from_secs(secs);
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
        assert!(h.check_at(at(301)).healthy);
        assert!(h.check_at(at(500)).healthy);
        assert!(!h.check_at(at(501)).healthy);
        // A stamp never moves back.
        h.stamp_at(at(10));
        assert!(h.check_at(at(500)).healthy);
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
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router(health)).await });
        let get = || async move {
            let r = reqwest::get(format!("http://{addr}/healthz"))
                .await
                .unwrap();
            let status = r.status().as_u16();
            (status, r.json::<serde_json::Value>().await.unwrap())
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
        server.abort();
    }
}
