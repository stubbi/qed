//! Steps of one run that run at once on the run's volume (ADR 0024). The pipeline starts a step
//! once the steps it reads from have finished; here a step waits for its share of the run's
//! memory, then until no other step of the run writes what it reads or writes, or reads what it
//! writes. A step's copy onto the volume also waits while a step that already has its inputs reads
//! a path the copy would change, and while a step Job a stopped worker left reads or writes it
//! (ADR 0053). And while a pod of the run is live, every other pod of the run must go to its node:
//! the run's ReadWriteOnce volume is attached there.

use std::sync::Mutex;

use tokio::sync::{Notify, Semaphore, SemaphorePermit};

/// The run's share of memory and the paths its running steps hold.
pub(super) struct Steps {
    /// The run's memory, in MiB.
    memory: Semaphore,
    mib: u32,
    held: Mutex<Held>,
    released: Notify,
}

#[derive(Default)]
struct Held {
    next: u64,
    claims: Vec<Claim>,
    holds: Vec<Hold>,
}

/// The paths a step Job a stopped worker left uses on the volume, until a step follows it to its
/// end or it is deleted (ADR 0053, decision 8). No step's claim waits for it; a copy onto the
/// volume does.
struct Hold {
    id: u64,
    /// Read while its pod runs.
    reads: Vec<String>,
    /// Written while its pod runs, and its outputs on the volume until a step copies them back.
    writes: Vec<String>,
    job: String,
    /// Its Job's UID: a Job of the same name made since is another.
    uid: String,
}

/// The paths of the volume, relative to it, that one step reads and writes.
struct Claim {
    id: u64,
    reads: Vec<String>,
    writes: Vec<String>,
    /// The step's inputs are on the volume: its Job may be running.
    staged: bool,
}

/// Whether one of the two paths is the other or contains it.
pub(super) fn overlaps(a: &str, b: &str) -> bool {
    let under =
        |x: &str, y: &str| x.len() > y.len() && x.starts_with(y) && x[y.len()..].starts_with('/');
    a == b || under(a, b) || under(b, a)
}

pub(super) fn any_overlap(a: &[String], b: &[String]) -> bool {
    a.iter().any(|x| b.iter().any(|y| overlaps(x, y)))
}

impl Steps {
    /// A run whose steps together request at most `memory` bytes at once.
    pub(super) fn new(memory: u64) -> Steps {
        let mib = u32::try_from(memory.div_ceil(1 << 20))
            .unwrap_or(u32::MAX)
            .clamp(1, Semaphore::MAX_PERMITS as u32);
        Steps {
            memory: Semaphore::new(mib as usize),
            mib,
            held: Mutex::new(Held::default()),
            released: Notify::new(),
        }
    }

    fn mib_of(&self, bytes: u64) -> u32 {
        u32::try_from(bytes.div_ceil(1 << 20))
            .unwrap_or(u32::MAX)
            .clamp(1, self.mib)
    }

    /// Wait until the run has `bytes` of memory free and take it. A step that asks for more than
    /// the run has takes all of it, and so runs alone.
    pub(super) async fn memory(&self, bytes: u64) -> Option<SemaphorePermit<'_>> {
        // The semaphore is never closed.
        self.memory.acquire_many(self.mib_of(bytes)).await.ok()
    }

    /// [`Steps::memory`] when the run has `bytes` free now.
    pub(super) fn try_memory(&self, bytes: u64) -> Option<SemaphorePermit<'_>> {
        self.memory.try_acquire_many(self.mib_of(bytes)).ok()
    }

    /// Take `bytes` of the run's memory, if it is free now, for a pod no step of this worker
    /// started: a step Job a stopped worker left running (ADR 0053). Returns the MiB to give back
    /// with [`Steps::give_back`].
    pub(super) fn hold(&self, bytes: u64) -> Option<u32> {
        let mib = self.mib_of(bytes);
        self.memory.try_acquire_many(mib).ok().map(|p| {
            p.forget();
            mib
        })
    }

    /// Give back memory taken with [`Steps::hold`].
    pub(super) fn give_back(&self, mib: u32) {
        self.memory.add_permits(mib as usize);
    }

    /// Wait until no step of the run writes what this one reads or writes, or reads what it
    /// writes, then hold these paths until the returned claim is dropped.
    pub(super) async fn claim(&self, reads: Vec<String>, writes: Vec<String>) -> Claimed<'_> {
        loop {
            let released = self.released.notified();
            tokio::pin!(released);
            released.as_mut().enable();
            {
                let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
                let conflict = held.claims.iter().any(|c| {
                    any_overlap(&writes, &c.reads)
                        || any_overlap(&writes, &c.writes)
                        || any_overlap(&reads, &c.writes)
                });
                if !conflict {
                    held.next += 1;
                    let id = held.next;
                    held.claims.push(Claim {
                        id,
                        reads,
                        writes,
                        staged: false,
                    });
                    return Claimed { steps: self, id };
                }
            }
            released.await;
        }
    }

    /// A future that ends when a step of the run lets go of its paths. Make it before looking at
    /// what is held, so that no release between the look and the wait is missed.
    pub(super) fn released(&self) -> tokio::sync::futures::Notified<'_> {
        self.released.notified()
    }

    /// Whether a step other than `claimed` whose inputs are on the volume reads one of `paths`,
    /// or a step Job a stopped worker left uses one ([`Steps::hold_paths`]).
    pub(super) fn read_while_running(&self, paths: &[String], claimed: &Claimed<'_>) -> bool {
        let held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        held.claims
            .iter()
            .any(|c| c.id != claimed.id && c.staged && any_overlap(paths, &c.reads))
            || held
                .holds
                .iter()
                .any(|h| any_overlap(paths, &h.reads) || any_overlap(paths, &h.writes))
    }

    /// Whether a step Job a stopped worker left uses one of `paths`.
    pub(super) fn held_by_orphans(&self, paths: &[String]) -> bool {
        let held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        held.holds
            .iter()
            .any(|h| any_overlap(paths, &h.reads) || any_overlap(paths, &h.writes))
    }

    /// Hold the paths the step Job `job` of UID `uid` a stopped worker left reads and writes,
    /// until [`Steps::let_go`]: no copy onto the volume changes them meanwhile.
    pub(super) fn hold_paths(
        &self,
        job: &str,
        uid: &str,
        reads: Vec<String>,
        writes: Vec<String>,
    ) -> u64 {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        held.next += 1;
        let id = held.next;
        held.holds.push(Hold {
            id,
            reads,
            writes,
            job: job.into(),
            uid: uid.into(),
        });
        id
    }

    /// The held Job's pod ended: it reads nothing more, and its outputs stay held.
    pub(super) fn ended(&self, hold: u64) {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = held.holds.iter_mut().find(|h| h.id == hold) {
            h.reads.clear();
        }
        drop(held);
        self.released.notify_waiters();
    }

    /// The holds, with their Jobs and those Jobs' UIDs, of step Jobs whose pods may still read.
    pub(super) fn reading_holds(&self) -> Vec<(u64, String, String)> {
        let held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        held.holds
            .iter()
            .filter(|h| !h.reads.is_empty())
            .map(|h| (h.id, h.job.clone(), h.uid.clone()))
            .collect()
    }

    /// Let go of a hold.
    pub(super) fn let_go(&self, hold: u64) {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        held.holds.retain(|h| h.id != hold);
        drop(held);
        self.released.notify_waiters();
    }

    /// The holds, with their Jobs and those Jobs' UIDs, of the step Jobs a step that reads `reads`
    /// and writes `writes` would change what they read or write, or read what they write.
    pub(super) fn conflicting_holds(
        &self,
        reads: &[String],
        writes: &[String],
    ) -> Vec<(u64, String, String)> {
        let held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        held.holds
            .iter()
            .filter(|h| {
                any_overlap(&h.writes, reads)
                    || any_overlap(&h.writes, writes)
                    || any_overlap(&h.reads, writes)
            })
            .map(|h| (h.id, h.job.clone(), h.uid.clone()))
            .collect()
    }
}

/// Paths a step holds; dropping it lets them go.
pub(super) struct Claimed<'a> {
    steps: &'a Steps,
    id: u64,
}

impl Claimed<'_> {
    /// The step's inputs are on the volume.
    pub(super) fn staged(&self) {
        let mut held = self.steps.held.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = held.claims.iter_mut().find(|c| c.id == self.id) {
            c.staged = true;
        }
    }
}

impl Drop for Claimed<'_> {
    fn drop(&mut self) {
        let mut held = self.steps.held.lock().unwrap_or_else(|e| e.into_inner());
        held.claims.retain(|c| c.id != self.id);
        drop(held);
        self.steps.released.notify_waiters();
    }
}

/// Where the run's live pods are. A pod is live from its Job's creation until the Job has ended.
#[derive(Default)]
pub(super) struct Placement {
    live: Mutex<Live>,
    changed: Notify,
}

#[derive(Default)]
struct Live {
    pods: usize,
    /// The node of the run's live pods, once one of them is placed.
    node: Option<String>,
}

/// Where a Job of the run may go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Place {
    /// No other pod of the run is live: any node, the run's last one preferred.
    Free,
    /// The node of the run's live pods, where its volume is attached.
    Required(String),
}

impl Placement {
    /// Wait until a Job may be made, and count its pod as live until the returned guard is
    /// dropped. While a live pod of the run is not placed yet, nobody knows where the volume will
    /// be, so the Job waits until it is placed or has ended.
    pub(super) async fn enter(&self) -> (Place, Entered<'_>) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
                let place = match (live.pods, &live.node) {
                    (0, _) => Some(Place::Free),
                    (_, Some(node)) => Some(Place::Required(node.clone())),
                    _ => None,
                };
                if let Some(place) = place {
                    live.pods += 1;
                    return (place, Entered { placement: self });
                }
            }
            changed.await;
        }
    }

    /// Count a live pod of the run that is placed on `node` and that no step of this worker started:
    /// a step Job a stopped worker left running (ADR 0053). Returns false, counting nothing, when
    /// the run's live pods are on another node. [`Placement::leave`] ends it.
    pub(super) fn hold(&self, node: &str) -> bool {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        match &live.node {
            Some(n) if n != node => return false,
            None if live.pods > 0 => return false,
            _ => {}
        }
        live.pods += 1;
        live.node = Some(node.to_string());
        drop(live);
        self.changed.notify_waiters();
        true
    }

    /// A pod counted with [`Placement::hold`] ended.
    pub(super) fn leave(&self) {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        live.pods = live.pods.saturating_sub(1);
        if live.pods == 0 {
            live.node = None;
        }
        drop(live);
        self.changed.notify_waiters();
    }

    /// A live pod of the run was placed on `node`.
    pub(super) fn placed(&self, node: &str) {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        if live.pods > 0 && live.node.is_none() {
            live.node = Some(node.to_string());
        }
        drop(live);
        self.changed.notify_waiters();
    }
}

/// A live pod of the run; dropping it says that its Job has ended.
pub(super) struct Entered<'a> {
    placement: &'a Placement,
}

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        self.placement.leave();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn paths(p: &[&str]) -> Vec<String> {
        p.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_path_overlaps_itself_and_what_it_contains_only() {
        assert!(overlaps("exports", "exports"));
        assert!(overlaps("exports", "exports/solution.ndjson"));
        assert!(overlaps("exports/solution.ndjson", "exports"));
        assert!(!overlaps("exports", "exports-other"));
        assert!(!overlaps(
            "exports/describe-challenge",
            "exports/describe-solution"
        ));
        assert!(!overlaps("sealed/challenge", "sealed/solution"));
    }

    /// Readers share a path; a writer waits for its readers and other writers, and a reader for
    /// its writers.
    #[tokio::test]
    async fn a_step_waits_only_for_steps_whose_paths_conflict_with_its_own() {
        let steps = Steps::new(10 << 30);
        let a = steps
            .claim(paths(&["sealed/challenge"]), paths(&["build/solution"]))
            .await;
        let b = tokio::time::timeout(
            Duration::from_secs(1),
            steps.claim(
                paths(&["sealed/challenge"]),
                paths(&["exports/challenge.ndjson"]),
            ),
        )
        .await
        .expect("a second reader and a disjoint writer start at once");
        let late = tokio::time::timeout(
            Duration::from_millis(100),
            steps.claim(paths(&["build/solution/out.olean"]), vec![]),
        )
        .await;
        assert!(late.is_err(), "a reader of what a step writes waits");
        let late = tokio::time::timeout(
            Duration::from_millis(100),
            steps.claim(vec![], paths(&["sealed"])),
        )
        .await;
        assert!(late.is_err(), "a writer of what a step reads waits");
        let waiting = steps.claim(paths(&["build/solution"]), vec![]);
        drop(a);
        tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .expect("it starts once the writer is done");
        drop(b);
    }

    #[tokio::test]
    async fn a_copy_waits_for_running_readers_of_what_it_changes() {
        let steps = Steps::new(10 << 30);
        let reader = steps.claim(paths(&["exports"]), vec![]).await;
        let copier = steps.claim(paths(&["exports"]), vec![]).await;
        let changed = paths(&["exports/solution-as-target.ndjson"]);
        assert!(
            !steps.read_while_running(&changed, &copier),
            "a reader that has not started yet is not in the way"
        );
        reader.staged();
        assert!(steps.read_while_running(&changed, &copier));
        assert!(!steps.read_while_running(&paths(&["scratch"]), &copier));
        drop(reader);
        assert!(!steps.read_while_running(&changed, &copier));
    }

    /// A Job made while a pod of the run is live goes to that pod's node, and waits while that pod
    /// is not placed yet; with no live pod a Job may go anywhere.
    #[tokio::test]
    async fn a_jobs_place_is_the_node_of_the_runs_live_pods() {
        let placement = Placement::default();
        let (place, first) = placement.enter().await;
        assert_eq!(place, Place::Free);
        let waiting = tokio::time::timeout(Duration::from_millis(100), placement.enter()).await;
        assert!(waiting.is_err(), "the first pod is not placed yet");
        placement.placed("node-a");
        let (place, second) = placement.enter().await;
        assert_eq!(place, Place::Required("node-a".into()));
        drop(first);
        let (place, third) = placement.enter().await;
        assert_eq!(
            place,
            Place::Required("node-a".into()),
            "the second is still live there"
        );
        drop((second, third));
        let (place, _) = placement.enter().await;
        assert_eq!(place, Place::Free, "no pod of the run is live");
    }

    /// A pod that ends without being placed lets the Jobs waiting for its node go.
    #[tokio::test]
    async fn a_job_waiting_for_a_pod_that_ends_unplaced_goes_free() {
        let placement = Placement::default();
        let (_, first) = placement.enter().await;
        let waiting = placement.enter();
        tokio::pin!(waiting);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut waiting)
                .await
                .is_err()
        );
        drop(first);
        let (place, _) = tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .expect("it goes once the unplaced pod has ended");
        assert_eq!(place, Place::Free);
    }

    #[tokio::test]
    async fn the_runs_memory_bounds_its_steps_and_a_large_step_runs_alone() {
        let steps = Steps::new(10 << 30);
        let small = steps.memory(2 << 30).await;
        let large = tokio::time::timeout(Duration::from_millis(100), steps.memory(14 << 30)).await;
        assert!(
            large.is_err(),
            "a step larger than the run waits for all of it"
        );
        drop(small);
        let large = tokio::time::timeout(Duration::from_secs(1), steps.memory(14 << 30))
            .await
            .expect("and then takes all of it");
        assert!(
            tokio::time::timeout(Duration::from_millis(100), steps.memory(1))
                .await
                .is_err()
        );
        drop(large);
    }
}
