//! Bounds on compiled-module downloads (ADR 0023): how many one web process sends at once, how
//! many one client address has under way, and how long one may run or stall. A download that
//! stalls past its deadline stops counting against both bounds at once, whether or not its client
//! ever reads again, and ends with an error the next time its body is read.

use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use futures::{Stream, StreamExt};
use qed_core::blob::BlobStream;

/// The bounds.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Downloads under way at once.
    pub slots: usize,
    /// Downloads under way at once from one client address.
    pub per_client: usize,
    /// Downloads past their deadline whose connection is still open. Each holds at most two
    /// chunks of 256 KiB until its client reads or goes away.
    pub stalled: usize,
    /// The longest a download may go without its client taking a chunk.
    pub idle: Duration,
    /// The longest a download may take.
    pub total: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            slots: 16,
            per_client: 2,
            stalled: 32,
            idle: Duration::from_secs(60),
            total: Duration::from_secs(15 * 60),
        }
    }
}

/// One download under way.
pub struct Progress {
    client: String,
    started: Instant,
    last: Mutex<Instant>,
    limits: Limits,
}

impl Progress {
    fn expired(&self, now: Instant) -> bool {
        let last = *self.last.lock().unwrap_or_else(|e| e.into_inner());
        now.duration_since(last) > self.limits.idle
            || now.duration_since(self.started) > self.limits.total
    }

    fn touch(&self) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }
}

/// Why a download may not start.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// Every slot is taken, or too many stalled downloads hold their connections.
    Busy,
    /// This client address has as many downloads under way as it may.
    Client,
}

/// The downloads of one web process.
pub struct Downloads {
    limits: Limits,
    open: Mutex<Vec<Weak<Progress>>>,
}

impl Default for Downloads {
    fn default() -> Downloads {
        Downloads::new(Limits::default())
    }
}

impl Downloads {
    pub fn new(limits: Limits) -> Downloads {
        Downloads {
            limits,
            open: Mutex::default(),
        }
    }

    /// A slot for a download to `client`, held until the returned value and its body are dropped
    /// or the download passes its deadline.
    pub fn start(&self, client: &str) -> Result<Arc<Progress>, Refused> {
        let now = Instant::now();
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|w| w.strong_count() > 0);
        let live: Vec<Arc<Progress>> = open.iter().filter_map(Weak::upgrade).collect();
        let (stalled, active): (Vec<_>, Vec<_>) = live.iter().partition(|p| p.expired(now));
        if active.len() >= self.limits.slots || stalled.len() >= self.limits.stalled {
            return Err(Refused::Busy);
        }
        if active.iter().filter(|p| p.client == client).count() >= self.limits.per_client {
            return Err(Refused::Client);
        }
        let p = Arc::new(Progress {
            client: client.to_string(),
            started: now,
            last: Mutex::new(now),
            limits: self.limits,
        });
        open.push(Arc::downgrade(&p));
        Ok(p)
    }
}

/// `inner`, ended with an error once the download passes its deadline, and marking progress each
/// time its client takes a chunk. Holds `progress` until it is dropped.
pub fn bounded(
    inner: BlobStream,
    progress: Arc<Progress>,
) -> impl Stream<Item = Result<Vec<u8>, std::io::Error>> + Send {
    futures::stream::unfold(Some((inner, progress)), |state| async move {
        let (mut inner, progress) = state?;
        if progress.expired(Instant::now()) {
            let e = std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the download passed its deadline",
            );
            return Some((Err(e), None));
        }
        match inner.next().await? {
            Ok(chunk) => {
                progress.touch();
                Some((Ok(chunk), Some((inner, progress))))
            }
            Err(e) => Some((Err(std::io::Error::other(e.to_string())), None)),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(idle_ms: u64) -> Limits {
        Limits {
            slots: 3,
            per_client: 2,
            stalled: 2,
            idle: Duration::from_millis(idle_ms),
            total: Duration::from_secs(60),
        }
    }

    #[test]
    fn a_client_gets_its_share_and_the_process_its_slots() {
        let d = Downloads::new(limits(60_000));
        let a1 = d.start("a").unwrap();
        let _a2 = d.start("a").unwrap();
        assert_eq!(d.start("a").err(), Some(Refused::Client));
        let _b1 = d.start("b").unwrap();
        assert_eq!(d.start("c").err(), Some(Refused::Busy));
        drop(a1);
        assert!(d.start("a").is_ok(), "a finished download frees its slot");
    }

    /// A download whose client stops reading frees its slot at its deadline, without being read
    /// or dropped; stalled downloads that keep their connections open are bounded too.
    #[test]
    fn a_stalled_download_frees_its_slot_at_its_deadline() {
        let d = Downloads::new(limits(50));
        let held1 = d.start("a").unwrap();
        let held2 = d.start("a").unwrap();
        assert_eq!(d.start("a").err(), Some(Refused::Client));
        std::thread::sleep(Duration::from_millis(80));
        // Two stalled downloads reach the stalled bound of two.
        assert_eq!(d.start("b").err(), Some(Refused::Busy));
        drop(held2);
        let again = d
            .start("a")
            .expect("one stalled download is within the bound");
        drop((held1, again));
    }

    #[tokio::test]
    async fn a_stream_ends_with_an_error_past_its_deadline() {
        let d = Downloads::new(limits(50));
        let p = d.start("a").unwrap();
        let chunks: BlobStream =
            Box::pin(futures::stream::iter((0..3).map(|i| Ok(vec![i as u8; 4]))));
        let mut s = Box::pin(bounded(chunks, p));
        assert!(s.next().await.unwrap().is_ok());
        tokio::time::sleep(Duration::from_millis(80)).await;
        let e = s.next().await.unwrap().unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
        assert!(s.next().await.is_none());
    }
}
