//! Steps of one run that run at once on the run's volume (ADR 0024). The pipeline starts a step
//! once the steps it reads from have finished; here a step waits for its share of the run's
//! memory, then until no other step of the run writes what it reads or writes, or reads what it
//! writes. A step's copy onto the volume also waits while a step that already has its inputs reads
//! a path the copy would change.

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

fn any_overlap(a: &[String], b: &[String]) -> bool {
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

    /// Wait until the run has `bytes` of memory free and take it. A step that asks for more than
    /// the run has takes all of it, and so runs alone.
    pub(super) async fn memory(&self, bytes: u64) -> Option<SemaphorePermit<'_>> {
        let mib = u32::try_from(bytes.div_ceil(1 << 20))
            .unwrap_or(u32::MAX)
            .clamp(1, self.mib);
        // The semaphore is never closed.
        self.memory.acquire_many(mib).await.ok()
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

    /// Whether a step other than `claimed` whose inputs are on the volume reads one of `paths`.
    pub(super) fn read_while_running(&self, paths: &[String], claimed: &Claimed<'_>) -> bool {
        let held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        held.claims
            .iter()
            .any(|c| c.id != claimed.id && c.staged && any_overlap(paths, &c.reads))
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
