//! Readback observations for diagnostics only. No scheduler decision uses this state.

use std::collections::HashMap;
use std::sync::Mutex;

use qed_verify::telemetry::AssignmentOverlapSample;

#[derive(Default)]
pub(super) struct Tracker(Mutex<HashMap<String, Run>>);

#[derive(Default)]
struct Run {
    next: u64,
    live: HashMap<u64, Option<String>>,
    last: Option<String>,
    /// All observations since the last gap between Jobs. Keep contradictory or missing
    /// terminal readbacks uncertain until another group of Jobs begins.
    group_node: Option<String>,
    group_uncertain: bool,
}

impl Run {
    fn record(&mut self, node: Option<&str>) {
        match (self.group_node.as_deref(), node) {
            (None, Some(node)) => self.group_node = Some(node.into()),
            (Some(earlier), Some(node)) if earlier == node => {}
            _ => self.group_uncertain = true,
        }
    }

    fn ended(&mut self, id: u64, node: Option<&str>) {
        self.live.remove(&id);
        self.record(node);
        if self.live.is_empty() {
            self.last = if self.group_uncertain {
                None
            } else {
                self.group_node.take()
            };
        }
    }
}

impl Tracker {
    pub(super) fn register(&self, run: &str) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(run.into())
            .or_default();
    }

    /// Forget `run`: its task left it without cleaning it up, and nothing of it is tracked.
    pub(super) fn forget(&self, run: &str) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(run);
    }

    pub(super) fn cleanup<'a>(&'a self, run: &'a str) -> Cleanup<'a> {
        Cleanup { tracker: self, run }
    }

    pub(super) fn begin<'a>(&'a self, run: &'a str) -> Job<'a> {
        let mut runs = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let state = runs.entry(run.into()).or_default();
        if state.live.is_empty() {
            state.group_node = None;
            state.group_uncertain = false;
        }
        let id = state.next;
        state.next += 1;
        state.live.insert(id, None);
        Job {
            tracker: self,
            run,
            id,
            ended: false,
        }
    }
}

/// Track cleanup until its local operation returns or is cancelled. Neither proves that the
/// cluster has deleted the objects. Dropping the guard avoids retaining abandoned runs forever.
pub(super) struct Cleanup<'a> {
    tracker: &'a Tracker,
    run: &'a str,
}

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        self.tracker
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(self.run);
    }
}

/// One count per other worker-tracked run, even if several Jobs of that run were observed.
/// An unknown live Job makes the run's assignment incomplete; never substitute the last node
/// while a new Job may be moving the volume. Use the last actual readback only between Jobs.
fn sample(
    runs: &HashMap<String, Run>,
    current: &str,
    node: Option<&str>,
    elapsed_ms: u64,
) -> AssignmentOverlapSample {
    let mut result = AssignmentOverlapSample {
        elapsed_ms,
        ..Default::default()
    };
    let mut overlapping = 0;
    for (id, other) in runs {
        if id == current {
            continue;
        }
        result.tracked_other_runs += 1;
        let nodes = if other.live.is_empty() {
            vec![other.last.as_deref()]
        } else {
            other.live.values().map(|n| n.as_deref()).collect()
        };
        let first = nodes[0];
        if first.is_none() || other.group_uncertain || nodes.iter().any(|n| *n != first) {
            result.other_runs_with_unknown_assignment += 1;
        }
        if let Some(node) = node
            && nodes.contains(&Some(node))
        {
            overlapping += 1;
        }
    }
    if node.is_some() {
        result.other_runs_on_node_lower_bound = Some(overlapping);
        if result.other_runs_with_unknown_assignment == 0 {
            result.other_runs_on_node = Some(overlapping);
        }
    }
    result
}

pub(super) struct Job<'a> {
    tracker: &'a Tracker,
    run: &'a str,
    id: u64,
    ended: bool,
}

impl Job<'_> {
    pub(super) fn early(&mut self, node: &str, elapsed_ms: u64) -> AssignmentOverlapSample {
        let node = (!node.is_empty()).then_some(node);
        let mut runs = self.tracker.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(run) = runs.get_mut(self.run) {
            run.live.insert(self.id, node.map(String::from));
            run.record(node);
        }
        sample(&runs, self.run, node, elapsed_ms)
    }

    pub(super) fn terminal(
        mut self,
        node: Option<&str>,
        elapsed_ms: u64,
    ) -> AssignmentOverlapSample {
        let mut node = node.filter(|n| !n.is_empty());
        let mut runs = self.tracker.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(run) = runs.get_mut(self.run) {
            let early = run.live.get(&self.id).and_then(|node| node.as_deref());
            if early.is_some_and(|early| node != Some(early)) {
                // An absent or conflicting terminal readback must not be treated as a confirmed
                // assignment for future gaps. Preserve the earlier sample on the attempt.
                node = None;
            }
            run.ended(self.id, node);
        }
        self.ended = true;
        sample(&runs, self.run, node, elapsed_ms)
    }
}

impl Drop for Job<'_> {
    fn drop(&mut self) {
        if !self.ended
            && let Some(run) = self
                .tracker
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(self.run)
        {
            run.ended(self.id, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observed_overlap_survives_gaps_and_counts_runs_not_jobs() {
        let tracker = Tracker::default();
        for run in ["a", "b", "c"] {
            tracker.register(run);
        }
        let mut first = tracker.begin("a");
        let mut parallel = tracker.begin("a");
        first.early("node-a", 12);
        parallel.early("node-a", 14);
        let mut second = tracker.begin("b");
        let sample = second.early("node-a", 17);
        assert_eq!(sample.tracked_other_runs, 2);
        assert_eq!(sample.other_runs_with_unknown_assignment, 1);
        assert_eq!(sample.other_runs_on_node_lower_bound, Some(1));
        assert_eq!(sample.other_runs_on_node, None);

        first.terminal(Some("node-a"), 20);
        parallel.terminal(Some("node-a"), 21);
        let mut third = tracker.begin("c");
        assert_eq!(third.early("node-b", 22).other_runs_on_node, Some(0));
        let sample = second.terminal(Some("node-a"), 25);
        assert_eq!(sample.other_runs_on_node, Some(1));

        let draining = tracker.cleanup("a");
        let sample = tracker.begin("b").terminal(Some("node-a"), 27);
        assert_eq!(sample.other_runs_on_node, Some(1));
        drop(draining);
        let sample = third.terminal(Some("node-b"), 29);
        assert_eq!(sample.tracked_other_runs, 1);
        assert_eq!(sample.other_runs_on_node, Some(0));
    }

    #[test]
    fn missing_or_conflicting_readback_is_not_an_idle_claim() {
        let tracker = Tracker::default();
        tracker.register("a");
        tracker.register("b");
        let mut first = tracker.begin("a");
        assert_eq!(first.early("node-a", 3).other_runs_on_node, None);
        let second = tracker.begin("b");
        let sample = second.terminal(None, 5);
        assert_eq!(sample.other_runs_on_node_lower_bound, None);
        assert_eq!(sample.other_runs_on_node, None);
        let sample = first.terminal(Some("node-b"), 7);
        assert_eq!(sample.other_runs_on_node_lower_bound, None);
        assert_eq!(sample.other_runs_on_node, None);
        let mut next = tracker.begin("b");
        let sample = next.early("node-a", 9);
        assert_eq!(sample.other_runs_with_unknown_assignment, 1);
        assert_eq!(sample.other_runs_on_node_lower_bound, Some(0));
        assert_eq!(sample.other_runs_on_node, None);
    }

    #[test]
    fn contradictory_parallel_job_readbacks_leave_the_next_gap_unknown() {
        let tracker = Tracker::default();
        tracker.register("a");
        tracker.register("b");
        let mut first = tracker.begin("a");
        let mut parallel = tracker.begin("a");
        first.early("node-a", 1);
        parallel.early("node-b", 2);
        first.terminal(Some("node-a"), 3);
        parallel.terminal(Some("node-b"), 4);
        let sample = tracker.begin("b").terminal(Some("node-b"), 5);
        assert_eq!(sample.other_runs_with_unknown_assignment, 1);
        assert_eq!(sample.other_runs_on_node, None);
        tracker.begin("a").terminal(Some("node-b"), 6);
        let sample = tracker.begin("b").terminal(Some("node-b"), 7);
        assert_eq!(sample.other_runs_on_node, Some(1));
    }

    #[test]
    fn an_unfinished_job_makes_a_last_assignment_uncertain() {
        let tracker = Tracker::default();
        tracker.register("a");
        tracker.register("b");
        tracker.begin("a").terminal(Some("node-a"), 1);
        let mut first = tracker.begin("b");
        assert_eq!(first.early("node-a", 3).other_runs_on_node, Some(1));
        let cancelled = tracker.begin("a");
        let sample = first.terminal(Some("node-a"), 5);
        assert_eq!(sample.other_runs_with_unknown_assignment, 1);
        assert_eq!(sample.other_runs_on_node, None);
        drop(cancelled);
        let sample = tracker.begin("b").terminal(Some("node-a"), 7);
        assert_eq!(sample.other_runs_with_unknown_assignment, 1);
        assert_eq!(sample.other_runs_on_node, None);
    }
}
