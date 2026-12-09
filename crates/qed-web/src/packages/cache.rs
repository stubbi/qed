//! Bounded reuse of checked public allocation bytes. Never caches entitlement.

use std::{
    collections::{HashMap, VecDeque},
    fmt::Write,
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use axum::body::Bytes;
use qed_core::package::{
    Scope,
    artifacts::{
        ArtifactError, ArtifactResult,
        allocated::{AllocationPort, AllocationVersion, read_verified_bytes},
    },
};
use tokio::sync::Mutex as Flight;

use super::{DOWNLOAD_SLOTS, MAX_DOWNLOAD_BYTES, READ_TIMEOUT};

// The web pod has a 256 MiB memory limit. This is additional to the existing
// bounded request/response slots, not a second unbounded response store.
const RESIDENT_BYTES: usize = 8 << 20;
const MAX_ENTRIES: usize = 128;
const MAX_CACHED_ARTIFACT: u64 = 1 << 20;
const TTL: Duration = Duration::from_secs(60);

type FlightMap = HashMap<AllocationVersion, Weak<Flight<()>>>;
struct Entry {
    selected: AllocationVersion,
    bytes: Bytes,
    expires: Instant,
}
#[derive(Default)]
struct State {
    // With at most 128 entries, the simple bounded LRU scan avoids a second
    // index and linked-list bookkeeping. Never hash the payload under this lock.
    entries: VecDeque<Entry>,
    flights: FlightMap,
}
impl State {
    fn prune(&mut self, now: Instant) {
        self.entries.retain(|entry| now < entry.expires);
    }
    fn resident(&self) -> (usize, usize) {
        (
            self.entries.len(),
            self.entries.iter().map(|e| e.bytes.len()).sum(),
        )
    }
}

#[derive(Default)]
pub(super) struct ByteCache {
    state: Mutex<State>,
    hits: AtomicU64,
    loads: AtomicU64,
    bypasses: AtomicU64,
}

impl ByteCache {
    fn state(&self) -> ArtifactResult<MutexGuard<'_, State>> {
        self.state.lock().map_err(|_| ArtifactError::StoreFailure)
    }

    fn check(selected: &AllocationVersion, bytes: &Bytes) -> ArtifactResult<()> {
        if selected.key().scope() != Scope::Public {
            return Err(ArtifactError::RecordMismatch);
        }
        if bytes.len() as u64 != selected.key().artifact().bytes() {
            return Err(ArtifactError::LengthMismatch);
        }
        if qed_core::sha256_hex(bytes) != selected.key().artifact().sha256() {
            return Err(ArtifactError::DigestMismatch);
        }
        Ok(())
    }

    fn hit(&self, selected: &AllocationVersion, now: Instant) -> ArtifactResult<Option<Bytes>> {
        let bytes = {
            let mut state = self.state()?;
            state.prune(now);
            let Some(index) = state.entries.iter().position(|e| e.selected == *selected) else {
                return Ok(None);
            };
            let Some(entry) = state.entries.remove(index) else {
                return Err(ArtifactError::StoreFailure);
            };
            let bytes = entry.bytes.clone();
            state.entries.push_back(entry);
            bytes
        };
        // A hit is immutable checked memory, but still verify length and SHA
        // outside the cache lock before passing it to the caller's second
        // authorization check. Never deliver or retry a corrupted hit.
        if let Err(error) = Self::check(selected, &bytes) {
            self.state()?
                .entries
                .retain(|entry| entry.selected != *selected);
            return Err(error);
        }
        self.hits.fetch_add(1, Ordering::Relaxed);
        Ok(Some(bytes))
    }

    fn insert(
        &self,
        selected: &AllocationVersion,
        bytes: Bytes,
        now: Instant,
    ) -> ArtifactResult<()> {
        if selected.key().artifact().bytes() > MAX_CACHED_ARTIFACT {
            return Err(ArtifactError::TransportLimit);
        }
        Self::check(selected, &bytes)?;
        let mut state = self.state()?;
        state.prune(now);
        state.entries.retain(|entry| entry.selected != *selected);
        let (mut count, mut size) = state.resident();
        while count >= MAX_ENTRIES || size + bytes.len() > RESIDENT_BYTES {
            let Some(entry) = state.entries.pop_front() else {
                return Err(ArtifactError::StoreFailure);
            };
            count -= 1;
            size -= entry.bytes.len();
        }
        state.entries.push_back(Entry {
            selected: selected.clone(),
            bytes,
            expires: now + TTL,
        });
        Ok(())
    }

    fn flight(&self, selected: &AllocationVersion) -> ArtifactResult<Arc<Flight<()>>> {
        let mut state = self.state()?;
        state.flights.retain(|_, lock| lock.strong_count() != 0);
        if let Some(existing) = state.flights.get(selected).and_then(Weak::upgrade) {
            return Ok(existing);
        }
        if state.flights.len() >= DOWNLOAD_SLOTS {
            return Err(ArtifactError::StoreFailure);
        }
        let lock = Arc::new(Flight::new(()));
        state
            .flights
            .insert(selected.clone(), Arc::downgrade(&lock));
        Ok(lock)
    }

    /// Reuse only exact immutable bytes selected by the caller's current
    /// entitlement. The caller still checks that entitlement after this call.
    /// Cancellation drops the flight guard; there is no detached provider task.
    pub(super) async fn read(
        &self,
        port: &dyn AllocationPort,
        selected: &AllocationVersion,
    ) -> ArtifactResult<Bytes> {
        if selected.key().scope() != Scope::Public || selected.store_id() != port.store_id() {
            return Err(ArtifactError::RecordMismatch);
        }
        if selected.key().artifact().bytes() > MAX_DOWNLOAD_BYTES {
            return Err(ArtifactError::TransportLimit);
        }
        if selected.key().artifact().bytes() > MAX_CACHED_ARTIFACT {
            self.bypasses.fetch_add(1, Ordering::Relaxed);
            return read_verified_bytes(port, selected, MAX_DOWNLOAD_BYTES, READ_TIMEOUT)
                .await
                .map(Bytes::from);
        }
        tokio::time::timeout(READ_TIMEOUT, async {
            if let Some(bytes) = self.hit(selected, Instant::now())? {
                return Ok(bytes);
            }
            let flight = self.flight(selected)?;
            let _guard = flight.lock().await;
            if let Some(bytes) = self.hit(selected, Instant::now())? {
                return Ok(bytes);
            }
            self.loads.fetch_add(1, Ordering::Relaxed);
            let raw = read_verified_bytes(port, selected, MAX_DOWNLOAD_BYTES, READ_TIMEOUT).await?;
            let bytes = Bytes::from(raw);
            self.insert(selected, bytes.clone(), Instant::now())?;
            Ok(bytes)
        })
        .await
        .map_err(|_| ArtifactError::Timeout("registry byte read or flight wait"))?
    }

    pub(super) fn render_metrics(&self, out: &mut String) {
        let _ = writeln!(
            out,
            "# HELP qed_registry_byte_reads_total Exact public byte read treatment, before final entitlement check.\n# TYPE qed_registry_byte_reads_total counter"
        );
        for (treatment, count) in [
            ("hit", &self.hits),
            ("load", &self.loads),
            ("bypass", &self.bypasses),
        ] {
            let _ = writeln!(
                out,
                "qed_registry_byte_reads_total{{treatment=\"{treatment}\"}} {}",
                count.load(Ordering::Relaxed)
            );
        }
        if let Ok(mut state) = self.state() {
            state.prune(Instant::now());
            let (entries, bytes) = state.resident();
            let flights = state
                .flights
                .values()
                .filter(|f| f.strong_count() != 0)
                .count();
            for (metric, help, value) in [
                (
                    "qed_registry_byte_cache_entries",
                    "Resident verified byte cache entries.",
                    entries,
                ),
                (
                    "qed_registry_byte_cache_resident_bytes",
                    "Payload bytes retained by the registry byte cache.",
                    bytes,
                ),
                (
                    "qed_registry_byte_cache_flight_keys",
                    "Live cacheable read flight keys.",
                    flights,
                ),
            ] {
                let _ = writeln!(
                    out,
                    "# HELP {metric} {help}\n# TYPE {metric} gauge\n{metric} {value}"
                );
            }
        }
    }

    #[cfg(test)]
    fn resident(&self) -> (usize, usize) {
        self.state().unwrap().resident()
    }
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
