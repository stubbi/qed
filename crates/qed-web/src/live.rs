//! What a person follows at the screen, sent as it changes (ADR 0055, decision 4): a course check
//! on `/learn/{course}/checks/{id}/events` and a native draft on
//! `/api/v1/native/drafts/{id}/events`, as server-sent events.
//!
//! The database announces each change of a candidate's state and of its run's steps on
//! `jobs::CHECK_CHANNEL` (migration 0441). One connection per web process listens ([`listen`]),
//! and each open stream reads its check again when one of its candidates is announced. A stream
//! also reads again every few seconds, for where a queued check stands and in case a notification
//! or the connection was lost; a page that cannot open a stream asks as before.
//!
//! Streams are bounded: [`PER_FOLLOWER`] for one learner or account and [`PER_PROCESS`] in all
//! ([`Changes::open`]). A stream checks every [`RECHECK_READS`] reads that whoever opened it still
//! may, and every stream ends at once when the process stops ([`Changes::stop`]). A page or client
//! refused a stream, or whose stream ended early, asks as before.

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::{HeaderValue, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures::Stream;
use futures::stream;
use qed_core::db::jobs;
use sqlx::PgPool;
use sqlx::postgres::PgListener;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use uuid::Uuid;

/// How long one stream stays open. The page then asks as it did before streams.
pub const LONGEST: Duration = Duration::from_secs(30 * 60);

/// How often a stream reads again without an announcement: a queued check for where it stands,
/// anything else in case one was lost.
pub const QUEUED_EVERY: Duration = Duration::from_secs(2);
pub const RUNNING_EVERY: Duration = Duration::from_secs(5);

/// The streams one learner or account may hold open at once: as many as the checks it may have in
/// flight (ADR 0055, decision 1). One more is refused with 429.
pub const PER_FOLLOWER: usize = 4;

/// The streams one web process holds open at once. A stream holds no connection between its
/// reads and reads at most every 2 s by itself: 256 streams of queued checks make 128 reads a
/// second, of a few milliseconds each (in CI an event reached its client 2 to 4 ms after its
/// change, the read included), which keeps one or two of the pool's 16 connections busy and leaves
/// the rest to pages. One more is refused with 503.
pub const PER_PROCESS: usize = 256;

/// The reads of a stream between two checks that whoever opened it still may: a revoked token or
/// an ended session stops its streams within this many reads, at most 50 s without a change.
pub const RECHECK_READS: u32 = 10;

/// What a refused stream answers in `Retry-After`, in seconds. The page polls meanwhile.
pub const RETRY_AFTER: &str = "30";

/// The candidates announced on `jobs::CHECK_CHANNEL`, for every stream of this process; the
/// streams open, by follower; and whether the process is stopping.
pub struct Changes {
    tx: broadcast::Sender<Uuid>,
    stop: watch::Sender<bool>,
    open: Arc<Semaphore>,
    followers: Arc<Mutex<HashMap<String, usize>>>,
    per_follower: usize,
}

impl Default for Changes {
    fn default() -> Changes {
        Changes::with_limits(PER_PROCESS, PER_FOLLOWER)
    }
}

/// Why a stream was not opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Its learner or account holds [`PER_FOLLOWER`] streams already: 429.
    Follower,
    /// The process holds [`PER_PROCESS`] streams already: 503.
    Process,
    /// The process is stopping: 503.
    Stopping,
}

/// One open stream's place, given back when the stream ends or its client goes.
pub struct Slot {
    _permit: OwnedSemaphorePermit,
    follower: String,
    followers: Arc<Mutex<HashMap<String, usize>>>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut followers = self.followers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = followers.get_mut(&self.follower) {
            *n -= 1;
            if *n == 0 {
                followers.remove(&self.follower);
            }
        }
    }
}

impl Changes {
    /// At most `per_process` streams in all and `per_follower` for each learner or account.
    pub fn with_limits(per_process: usize, per_follower: usize) -> Changes {
        // A stream that falls this far behind reads again (`RecvError::Lagged`).
        let (tx, _) = broadcast::channel(4096);
        Changes {
            tx,
            stop: watch::Sender::new(false),
            open: Arc::new(Semaphore::new(per_process)),
            followers: Arc::default(),
            per_follower,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Uuid> {
        self.tx.subscribe()
    }

    /// Tell the streams that `candidate` changed.
    pub fn announce(&self, candidate: Uuid) {
        let _ = self.tx.send(candidate);
    }

    /// The place of one more stream of `follower` (`owner:<id>`, `learner:<id>`), or why there is
    /// none.
    pub fn open(&self, follower: &str) -> Result<Slot, Refused> {
        if *self.stop.borrow() {
            return Err(Refused::Stopping);
        }
        let mut followers = self.followers.lock().unwrap_or_else(|e| e.into_inner());
        let n = followers.get(follower).copied().unwrap_or(0);
        if n >= self.per_follower {
            return Err(Refused::Follower);
        }
        let permit = Arc::clone(&self.open)
            .try_acquire_owned()
            .map_err(|_| Refused::Process)?;
        followers.insert(follower.to_string(), n + 1);
        Ok(Slot {
            _permit: permit,
            follower: follower.to_string(),
            followers: Arc::clone(&self.followers),
        })
    }

    /// End every stream at once and open no more: the process is stopping. Without it a rollout
    /// would wait for each stream's end, up to [`LONGEST`]. Pages then ask as before, and open
    /// their stream again on a process that runs.
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }
}

/// The channel a check of a submitted export announces its changes on, with its id
/// (`migrations/0453_export_checks.sql`).
pub const EXPORT_CHECK_CHANNEL: &str = "qed_export_check";

/// Listen on `jobs::CHECK_CHANNEL` and [`EXPORT_CHECK_CHANNEL`] for as long as the process runs,
/// with one connection of `db`, and announce each candidate or check to the streams. A failure to connect is retried after 1 s,
/// doubling to 30 s; meanwhile the streams read on their own every few seconds.
pub async fn listen(db: PgPool, changes: std::sync::Arc<Changes>) {
    let mut backoff = Duration::from_secs(1);
    loop {
        let connect = async {
            let mut l = PgListener::connect_with(&db).await?;
            l.listen_all([jobs::CHECK_CHANNEL, EXPORT_CHECK_CHANNEL])
                .await?;
            anyhow::Ok(l)
        };
        let mut listener = match connect.await {
            Ok(l) => l,
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), retry_secs = backoff.as_secs(),
                    "listening for check changes failed; streams read every few seconds meanwhile");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
        };
        backoff = Duration::from_secs(1);
        loop {
            match listener.try_recv().await {
                Ok(Some(n)) => {
                    if let Ok(id) = Uuid::parse_str(n.payload()) {
                        changes.announce(id);
                    }
                }
                // Reconnected: what changed meanwhile was not announced; the streams' own reads
                // cover it.
                Ok(None) => {}
                Err(sqlx::Error::PoolClosed) => return,
                Err(error) => {
                    tracing::warn!(error = %format!("{error:#}"),
                        "the check listener stopped; connecting again");
                    break;
                }
            }
        }
    }
}

/// What a stream sends for one read: the event's data, whether it is the last, and how long to
/// wait for an announcement before reading again.
pub struct Read {
    pub data: serde_json::Value,
    pub last: bool,
    pub every: Duration,
}

struct Following<F, A> {
    rx: broadcast::Receiver<Uuid>,
    stop: watch::Receiver<bool>,
    _slot: Slot,
    candidates: Vec<Uuid>,
    read: F,
    allowed: A,
    since_check: u32,
    sent: Option<String>,
    every: Duration,
    first: bool,
    done: bool,
    started: Instant,
}

/// Wait until one of `candidates` is announced, or `every` passes; `false` when the process stops
/// first.
async fn changed(
    rx: &mut broadcast::Receiver<Uuid>,
    stop: &mut watch::Receiver<bool>,
    candidates: &[Uuid],
    every: Duration,
) -> bool {
    let announced = async {
        loop {
            match rx.recv().await {
                Ok(id) if candidates.contains(&id) => return,
                Ok(_) => {}
                // Some announcements were missed: one of them may have been ours.
                Err(RecvError::Lagged(_)) => return,
                Err(RecvError::Closed) => std::future::pending::<()>().await,
            }
        }
    };
    tokio::select! {
        // A process that stops ends its streams; one whose `Changes` is gone too.
        _ = stop.wait_for(|stopping| *stopping) => false,
        _ = announced => true,
        _ = tokio::time::sleep(every) => true,
    }
}

/// Events named `event` from `read`: one at once, then one for each read that differs from the
/// last sent, after an announcement of one of `candidates` or a wait of the read's `every`. The
/// stream holds `slot` while it is open. It ends after a read that is the last, when `read` finds
/// nothing, when `allowed` says that whoever opened it no longer may (asked every
/// [`RECHECK_READS`] reads; `None`, the database did not answer, asks again at the next read),
/// when the process stops, or after [`LONGEST`]. A read the database does not answer sends a
/// comment, and the stream goes on.
pub fn follow<F, Fut, A, AFut>(
    changes: &Changes,
    slot: Slot,
    candidates: Vec<Uuid>,
    event: &'static str,
    read: F,
    allowed: A,
) -> impl Stream<Item = Result<Event, Infallible>> + Send + 'static
where
    F: Fn() -> Fut + Send + 'static,
    Fut: Future<Output = Result<Option<Read>, sqlx::Error>> + Send,
    A: Fn() -> AFut + Send + 'static,
    AFut: Future<Output = Option<bool>> + Send,
{
    let state = Following {
        // Subscribed before the first read, so that no change after it is missed.
        rx: changes.subscribe(),
        stop: changes.stop.subscribe(),
        _slot: slot,
        candidates,
        read,
        allowed,
        since_check: 0,
        sent: None,
        every: RUNNING_EVERY,
        first: true,
        done: false,
        started: Instant::now(),
    };
    stream::unfold(state, move |mut s| async move {
        loop {
            if s.done || s.started.elapsed() > LONGEST || *s.stop.borrow() {
                return None;
            }
            if !s.first {
                if !changed(&mut s.rx, &mut s.stop, &s.candidates, s.every).await {
                    return None;
                }
                // The first read follows the handler's own check of who asks.
                s.since_check += 1;
                if s.since_check >= RECHECK_READS {
                    match (s.allowed)().await {
                        Some(true) => s.since_check = 0,
                        Some(false) => return None,
                        None => {}
                    }
                }
            }
            s.first = false;
            match (s.read)().await {
                Ok(Some(r)) => {
                    s.every = r.every;
                    s.done = r.last;
                    let data = r.data.to_string();
                    if r.last || s.sent.as_deref() != Some(data.as_str()) {
                        let e = Event::default().event(event).data(&data);
                        s.sent = Some(data);
                        return Some((Ok(e), s));
                    }
                }
                Ok(None) => return None,
                Err(error) => {
                    tracing::warn!(%error, "reading a followed check failed");
                    return Some((Ok(Event::default().comment("retry")), s));
                }
            }
        }
    })
}

/// A response of `events`: kept alive every 15 s, never stored, and never buffered by a proxy.
pub fn respond(events: impl Stream<Item = Result<Event, Infallible>> + Send + 'static) -> Response {
    let mut r = Sse::new(events)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response();
    let h = r.headers_mut();
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    r
}
