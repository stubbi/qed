//! What a person follows at the screen, sent as it changes (ADR 0055, decision 4): a course check
//! on `/learn/{course}/checks/{id}/events` and a native draft on
//! `/api/v1/native/drafts/{id}/events`, as server-sent events.
//!
//! The database announces each change of a candidate's state and of its run's steps on
//! `jobs::CHECK_CHANNEL` (migration 0441). One connection per web process listens ([`listen`]),
//! and each open stream reads its check again when one of its candidates is announced. A stream
//! also reads again every few seconds, for where a queued check stands and in case a notification
//! or the connection was lost; a page that cannot open a stream asks as before.

use std::convert::Infallible;
use std::future::Future;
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
use uuid::Uuid;

/// How long one stream stays open. The page then asks as it did before streams.
pub const LONGEST: Duration = Duration::from_secs(30 * 60);

/// How often a stream reads again without an announcement: a queued check for where it stands,
/// anything else in case one was lost.
pub const QUEUED_EVERY: Duration = Duration::from_secs(2);
pub const RUNNING_EVERY: Duration = Duration::from_secs(5);

/// The candidates announced on `jobs::CHECK_CHANNEL`, for every stream of this process.
pub struct Changes {
    tx: broadcast::Sender<Uuid>,
}

impl Default for Changes {
    fn default() -> Changes {
        // A stream that falls this far behind reads again (`RecvError::Lagged`).
        let (tx, _) = broadcast::channel(4096);
        Changes { tx }
    }
}

impl Changes {
    pub fn subscribe(&self) -> broadcast::Receiver<Uuid> {
        self.tx.subscribe()
    }

    /// Tell the streams that `candidate` changed.
    pub fn announce(&self, candidate: Uuid) {
        let _ = self.tx.send(candidate);
    }
}

/// Listen on `jobs::CHECK_CHANNEL` for as long as the process runs, with one connection of `db`,
/// and announce each candidate to the streams. A failure to connect is retried after 1 s,
/// doubling to 30 s; meanwhile the streams read on their own every few seconds.
pub async fn listen(db: PgPool, changes: std::sync::Arc<Changes>) {
    let mut backoff = Duration::from_secs(1);
    loop {
        let connect = async {
            let mut l = PgListener::connect_with(&db).await?;
            l.listen(jobs::CHECK_CHANNEL).await?;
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

struct Following<F> {
    rx: broadcast::Receiver<Uuid>,
    candidates: Vec<Uuid>,
    read: F,
    sent: Option<String>,
    every: Duration,
    first: bool,
    done: bool,
    started: Instant,
}

/// Wait until one of `candidates` is announced, or `every` passes.
async fn changed(rx: &mut broadcast::Receiver<Uuid>, candidates: &[Uuid], every: Duration) {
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
        _ = announced => {}
        _ = tokio::time::sleep(every) => {}
    }
}

/// Events named `event` from `read`: one at once, then one for each read that differs from the
/// last sent, after an announcement of one of `candidates` or a wait of the read's `every`. The
/// stream ends after a read that is the last, when `read` finds nothing, or after [`LONGEST`]. A
/// read the database does not answer sends a comment, and the stream goes on.
pub fn follow<F, Fut>(
    changes: &Changes,
    candidates: Vec<Uuid>,
    event: &'static str,
    read: F,
) -> impl Stream<Item = Result<Event, Infallible>> + Send + 'static
where
    F: Fn() -> Fut + Send + 'static,
    Fut: Future<Output = Result<Option<Read>, sqlx::Error>> + Send,
{
    let state = Following {
        // Subscribed before the first read, so that no change after it is missed.
        rx: changes.subscribe(),
        candidates,
        read,
        sent: None,
        every: RUNNING_EVERY,
        first: true,
        done: false,
        started: Instant::now(),
    };
    stream::unfold(state, move |mut s| async move {
        loop {
            if s.done || s.started.elapsed() > LONGEST {
                return None;
            }
            if !s.first {
                changed(&mut s.rx, &s.candidates, s.every).await;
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
