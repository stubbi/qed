//! Bounds on compiled-module downloads (ADR 0023): how many one web process sends at once, how
//! many one client has open, and how long one may run or stall. A download that stalls past its
//! deadline stops taking one of the process's slots at once, whether or not its client ever reads
//! again, and ends with an error the next time its body is read. It counts against its client
//! until its body is dropped, which [`crate::send_timeout`] makes happen: a connection whose
//! client takes nothing for a minute is closed.

use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use futures::{Stream, StreamExt};
use qed_core::blob::BlobStream;

/// The bounds.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Downloads under way at once.
    pub slots: usize,
    /// Downloads open at once from one client: an IPv4 address or an IPv6 /64. A stalled one
    /// counts until its body is dropped.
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
    fn deadline_from(&self, last: Instant) -> Instant {
        (last + self.limits.idle).min(self.started + self.limits.total)
    }

    fn deadline(&self) -> Instant {
        self.deadline_from(*self.last.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn expired(&self, now: Instant) -> bool {
        now >= self.deadline()
    }

    /// Do not revive a slot that has already passed its deadline.
    fn touch(&self) -> bool {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if now >= self.deadline_from(*last) {
            return false;
        }
        *last = now;
        true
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

    /// A slot for a download to `client` (an address), held until the returned value and its
    /// body are dropped or the download passes its deadline. The client's share is held until
    /// they are dropped.
    pub fn start(&self, client: &str) -> Result<Arc<Progress>, Refused> {
        let now = Instant::now();
        let client = client_group(client);
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|w| w.strong_count() > 0);
        let live: Vec<Arc<Progress>> = open.iter().filter_map(Weak::upgrade).collect();
        if live.iter().filter(|p| p.client == client).count() >= self.limits.per_client {
            return Err(Refused::Client);
        }
        let (stalled, active): (Vec<_>, Vec<_>) = live.iter().partition(|p| p.expired(now));
        if active.len() >= self.limits.slots || stalled.len() >= self.limits.stalled {
            return Err(Refused::Busy);
        }
        let p = Arc::new(Progress {
            client,
            started: now,
            last: Mutex::new(now),
            limits: self.limits,
        });
        open.push(Arc::downgrade(&p));
        Ok(p)
    }
}

/// The client a download counts against: an IPv4 address, or the /64 of an IPv6 address, which
/// one subscriber usually holds whole. Anything else counts as itself.
fn client_group(client: &str) -> String {
    match client.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => {
                let s = v6.segments();
                format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
            }
        },
        Ok(ip) => ip.to_string(),
        Err(_) => client.to_string(),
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
        let timeout = || {
            let e = std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the download passed its deadline",
            );
            Some((Err(e), None))
        };
        let deadline = progress.deadline();
        if Instant::now() >= deadline {
            return timeout();
        }
        // A storage read may wait past either deadline. Check again on completion because
        // timeout_at can deliver a ready result even after its deadline.
        let Ok(next) = tokio::time::timeout_at(deadline.into(), inner.next()).await else {
            return timeout();
        };
        if progress.expired(Instant::now()) {
            return timeout();
        }
        match next? {
            Ok(chunk) if progress.touch() => Some((Ok(chunk), Some((inner, progress)))),
            Ok(_) => timeout(),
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

    fn chunks(n: usize) -> BlobStream {
        Box::pin(futures::stream::iter((0..n).map(|i| Ok(vec![i as u8; 4]))))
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
    /// or dropped, and keeps counting against its client until it is dropped. Stalled downloads
    /// that keep their connections open are bounded too.
    #[test]
    fn a_stalled_download_frees_its_slot_at_its_deadline() {
        let d = Downloads::new(limits(50));
        let held1 = d.start("a").unwrap();
        let held2 = d.start("a").unwrap();
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(
            d.start("a").err(),
            Some(Refused::Client),
            "stalled, still the client's"
        );
        // Two stalled downloads reach the stalled bound of two.
        assert_eq!(d.start("b").err(), Some(Refused::Busy));
        drop(held2);
        let b = d
            .start("b")
            .expect("one stalled download is within the bound");
        let again = d.start("a").expect("the client's dropped download is free");
        drop((held1, again, b));
    }

    /// One client that opens downloads and stops reading them, again and again, never holds more
    /// than its share, so the stalled bound stays open to everyone else.
    #[test]
    fn one_client_cannot_fill_the_stalled_bound() {
        let d = Downloads::new(Limits {
            idle: Duration::from_millis(20),
            ..Limits::default()
        });
        let mut held = Vec::new();
        for _ in 0..16 {
            for _ in 0..2 {
                held.extend(d.start("198.51.100.7").ok());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(held.len(), 2);
        assert!(d.start("203.0.113.9").is_ok());
    }

    /// An IPv6 client is its /64; an IPv4-mapped address is its IPv4 address.
    #[test]
    fn an_ipv6_client_is_its_64() {
        let d = Downloads::new(Limits::default());
        let _a = d.start("2001:db8:1:2::1").unwrap();
        let _b = d.start("2001:db8:1:2:ffff::9").unwrap();
        assert_eq!(d.start("2001:db8:1:2:abcd::5").err(), Some(Refused::Client));
        assert!(d.start("2001:db8:1:3::1").is_ok());
        let _c = d.start("192.0.2.1").unwrap();
        let _d = d.start("::ffff:192.0.2.1").unwrap();
        assert_eq!(d.start("192.0.2.1").err(), Some(Refused::Client));
    }

    #[tokio::test]
    async fn a_stream_ends_with_an_error_past_its_deadline() {
        let d = Downloads::new(limits(50));
        let p = d.start("a").unwrap();
        let mut s = Box::pin(bounded(chunks(3), p));
        assert!(s.next().await.unwrap().is_ok());
        tokio::time::sleep(Duration::from_millis(80)).await;
        let e = s.next().await.unwrap().unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
        assert!(s.next().await.is_none());
    }

    /// A pending storage read is subject to both download deadlines.
    #[tokio::test]
    async fn a_pending_storage_read_obeys_the_deadline() {
        for limits in [
            limits(30),
            Limits {
                idle: Duration::from_secs(60),
                total: Duration::from_millis(30),
                ..limits(30)
            },
        ] {
            let d = Downloads::new(limits);
            let p = d.start("a").unwrap();
            let slow: BlobStream = Box::pin(futures::stream::once(async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok(vec![0; 4])
            }));
            let mut stream = Box::pin(bounded(slow, p));
            let e = tokio::time::timeout(Duration::from_secs(2), stream.next())
                .await
                .expect("the read is bounded")
                .unwrap()
                .unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
            assert!(stream.next().await.is_none());
        }
    }

    /// A client that keeps taking chunks, each within the idle limit, is never cut off for being
    /// idle, however long the whole takes.
    #[tokio::test]
    async fn a_client_that_keeps_reading_is_not_idle() {
        let d = Downloads::new(limits(60));
        let p = d.start("a").unwrap();
        let mut s = Box::pin(bounded(chunks(6), p));
        let mut read = 0;
        while let Some(chunk) = s.next().await {
            chunk.expect("no deadline passes");
            read += 1;
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert_eq!(read, 6, "180 ms in all, three times the idle limit");
    }

    /// A download ends at its total, however steadily its client reads.
    #[tokio::test]
    async fn a_download_ends_at_its_total() {
        let d = Downloads::new(Limits {
            idle: Duration::from_secs(60),
            total: Duration::from_millis(100),
            ..limits(0)
        });
        let p = d.start("a").unwrap();
        let mut s = Box::pin(bounded(chunks(20), p));
        let mut read = 0;
        let e = loop {
            match s.next().await {
                Some(Ok(_)) => read += 1,
                Some(Err(e)) => break e,
                None => panic!("the whole was sent past the total"),
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
        assert!((3..20).contains(&read), "read {read} chunks");
    }
}
