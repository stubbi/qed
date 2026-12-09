//! Held scheduling-hint prototype. It is compiled only in tests and has no dispatch authority.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

const MAX_SELECTED: usize = 3;

/// The real adapter must validate the namespace, submitted Job spec and run label before
/// projecting a create response. A receipt alone supplies no verification result.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Receipt {
    run: String,
    job: String,
    uid: String,
}

/// Projected from a complete Pod list in the same namespace, after checking the actual
/// controller owner reference. Never project from an arbitrary label-only lookup.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Pod {
    run: String,
    name: String,
    uid: String,
    owner_job: String,
    owner_uid: String,
    node: Option<String>,
}

#[derive(Debug, Eq, PartialEq)]
enum Decision {
    /// No trial constraint. This never authorizes resubmitting an existing Job.
    Ordinary,
    Wait,
    /// The selected first decision was already spent.
    Started,
    Trial {
        exclude: Vec<String>,
        unknown: usize,
    },
}

#[derive(Debug, Eq, PartialEq)]
enum Observation {
    Waiting,
    Assigned,
    Stale,
    Unavailable,
}

#[derive(Debug)]
struct Active {
    /// The absolute bound of the first gate, in the caller's monotonic units.
    deadline: u64,
    job: Option<String>,
    receipt: Option<Receipt>,
    seen: Option<(String, String)>,
    assigned: Option<Pod>,
}

#[derive(Default)]
struct Intent {
    selected: BTreeMap<String, Active>,
    queue: VecDeque<String>,
    gate: Option<String>,
    disabled: bool,
}

impl Intent {
    /// Called only for a trusted selected run at its first dispatch opportunity.
    fn enqueue(&mut self, run: &str, deadline: u64) -> bool {
        if self.disabled
            || run.is_empty()
            || self.selected.len() >= MAX_SELECTED
            || self.selected.contains_key(run)
        {
            return false;
        }
        self.selected.insert(
            run.into(),
            Active {
                deadline,
                job: None,
                receipt: None,
                seen: None,
                assigned: None,
            },
        );
        self.queue.push_back(run.into());
        true
    }

    fn disable(&mut self) {
        // No claim about outstanding Jobs. Only discard the process-local hints.
        self.disabled = true;
        for active in self.selected.values_mut() {
            // Keep only the spent decision marker until local finish. It is not a drain proof.
            active.receipt = None;
            active.seen = None;
            active.assigned = None;
        }
        self.queue.clear();
        self.gate = None;
    }

    fn expire(&mut self, now: u64) {
        if self
            .gate
            .iter()
            .chain(&self.queue)
            .any(|run| self.selected.get(run).is_none_or(|a| now >= a.deadline))
        {
            self.disable();
        }
    }

    fn first(&mut self, run: &str, job: &str, now: u64) -> Decision {
        // Unselected work takes no gate and does not update its state.
        if !self.selected.contains_key(run) {
            return Decision::Ordinary;
        }
        self.expire(now);
        if self.selected.get(run).is_some_and(|a| a.job.is_some()) {
            return Decision::Started;
        }
        if self.disabled {
            return Decision::Ordinary;
        }
        if self.gate.is_some() || self.queue.front().is_some_and(|next| next != run) {
            return Decision::Wait;
        }
        if !self.queue.front().is_some_and(|next| next == run) {
            return Decision::Ordinary;
        }
        if job.is_empty()
            || self
                .selected
                .values()
                .any(|a| a.job.as_deref() == Some(job))
        {
            self.disable();
            return Decision::Ordinary;
        }
        let mut exclude = BTreeSet::new();
        let mut unknown = 0;
        for (peer, active) in &self.selected {
            if peer == run || active.job.is_none() {
                // Runs still waiting for their first dispatch are not yet observed.
                continue;
            }
            if let Some(node) = active.assigned.as_ref().and_then(|p| p.node.as_ref()) {
                exclude.insert(node.clone());
            } else {
                unknown += 1;
            }
        }
        if let Some(active) = self.selected.get_mut(run) {
            active.job = Some(job.into());
        }
        self.queue.pop_front();
        self.gate = Some(run.into());
        Decision::Trial {
            exclude: exclude.into_iter().collect(),
            unknown,
        }
    }

    fn created(&mut self, receipt: &Receipt, now: u64) -> Observation {
        if !self.selected.contains_key(&receipt.run) {
            return Observation::Stale;
        }
        self.expire(now);
        if self.disabled {
            return Observation::Unavailable;
        }
        let Some(active) = self.selected.get(&receipt.run) else {
            return Observation::Stale;
        };
        if active.job.as_deref() != Some(&receipt.job) {
            return Observation::Stale;
        }
        if receipt.uid.is_empty()
            || active
                .receipt
                .as_ref()
                .is_some_and(|prior| prior != receipt)
            || self.selected.iter().any(|(run, a)| {
                run != &receipt.run
                    && (a.receipt.as_ref().is_some_and(|r| r.uid == receipt.uid)
                        || a.seen.as_ref().is_some_and(|(_, uid)| *uid == receipt.uid))
            })
        {
            self.disable();
            return Observation::Unavailable;
        }
        if let Some(active) = self.selected.get_mut(&receipt.run) {
            active.receipt = Some(receipt.clone());
        }
        Observation::Waiting
    }

    fn observe(&mut self, receipt: &Receipt, pods: &[Pod], now: u64) -> Observation {
        if !self.selected.contains_key(&receipt.run) {
            return Observation::Stale;
        }
        self.expire(now);
        if self.disabled {
            return Observation::Unavailable;
        }
        let Some(active) = self.selected.get(&receipt.run) else {
            return Observation::Stale;
        };
        if active.job.as_deref() != Some(&receipt.job) {
            return Observation::Stale;
        }
        match &active.receipt {
            None => return Observation::Waiting,
            Some(prior) if prior != receipt => {
                self.disable();
                return Observation::Unavailable;
            }
            _ => {}
        }
        let p = match pods {
            // A missing read is unavailable, not evidence that a node changed.
            [] => return Observation::Waiting,
            [p] => p,
            _ => {
                self.disable();
                return Observation::Unavailable;
            }
        };
        if p.run != receipt.run
            || p.owner_job != receipt.job
            || p.owner_uid != receipt.uid
            || p.name.is_empty()
            || p.uid.is_empty()
            || p.uid == receipt.uid
            || active
                .seen
                .as_ref()
                .is_some_and(|(name, uid)| *name != p.name || *uid != p.uid)
            || active.assigned.as_ref().is_some_and(|prior| prior != p)
            || self.selected.iter().any(|(run, a)| {
                run != &receipt.run
                    && (a.receipt.as_ref().is_some_and(|r| r.uid == p.uid)
                        || a.seen.as_ref().is_some_and(|(_, uid)| *uid == p.uid))
            })
        {
            self.disable();
            return Observation::Unavailable;
        }
        if let Some(active) = self.selected.get_mut(&receipt.run) {
            active.seen = Some((p.name.clone(), p.uid.clone()));
        }
        if p.node.as_ref().is_none_or(String::is_empty) {
            return Observation::Waiting;
        }
        if let Some(active) = self.selected.get_mut(&receipt.run) {
            active.assigned = Some(p.clone());
        }
        if self.gate.as_deref() == Some(&receipt.run) {
            self.gate = None;
        }
        Observation::Assigned
    }

    /// Subsequent free Job: invalidate the peer hint until an exact new assignment.
    /// It never takes or waits for the first gate.
    fn later_free(&mut self, run: &str, job: &str) -> bool {
        if self.selected.get(run).is_none_or(|a| a.job.is_none())
            || self.disabled
            || self.gate.as_deref() == Some(run)
            || job.is_empty()
        {
            return false;
        }
        if self
            .selected
            .values()
            .any(|a| a.job.as_deref() == Some(job))
        {
            self.disable();
            return false;
        }
        let Some(active) = self.selected.get_mut(run) else {
            return false;
        };
        active.job = Some(job.into());
        active.receipt = None;
        active.seen = None;
        active.assigned = None;
        true
    }

    fn hint(&self, run: &str) -> Option<&str> {
        self.selected.get(run)?.assigned.as_ref()?.node.as_deref()
    }

    fn abandon_first(&mut self, run: &str) {
        if self.gate.as_deref() == Some(run) {
            self.disable();
        }
    }

    fn finish(&mut self, run: &str) {
        if self.gate.as_deref() == Some(run) {
            self.disable();
        }
        self.selected.remove(run);
        self.queue.retain(|r| r != run);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receipt(run: &str, job: &str) -> Receipt {
        Receipt {
            run: run.into(),
            job: job.into(),
            uid: format!("{job}-job-uid"),
        }
    }

    fn pod(r: &Receipt, node: &str) -> Pod {
        Pod {
            run: r.run.clone(),
            name: format!("{}-pod", r.job),
            uid: format!("{}-pod-uid", r.job),
            owner_job: r.job.clone(),
            owner_uid: r.uid.clone(),
            node: Some(node.into()),
        }
    }

    fn observe(tracker: &mut Intent, run: &str, job: &str, node: &str, now: u64) {
        let r = receipt(run, job);
        assert_eq!(tracker.created(&r, now), Observation::Waiting);
        assert_eq!(
            tracker.observe(&r, &[pod(&r, node)], now),
            Observation::Assigned
        );
    }

    #[test]
    fn fifo_selected_first_hints_survive_gaps_and_never_hold_unselected() {
        let mut t = Intent::default();
        assert!(t.enqueue("a", 100));
        assert!(t.enqueue("b", 100));
        assert!(t.enqueue("c", 100));
        assert_eq!(t.first("ordinary", "unselected", 1), Decision::Ordinary);
        assert_eq!(t.first("b", "b1", 1), Decision::Wait);
        assert_eq!(
            t.first("a", "a1", 2),
            Decision::Trial {
                exclude: vec![],
                unknown: 0
            }
        );
        assert_eq!(t.first("b", "b1", 3), Decision::Wait);
        observe(&mut t, "a", "a1", "node-a", 5);
        // No live Pod is needed for the retained historical observation.
        assert_eq!(
            t.first("b", "b1", 6),
            Decision::Trial {
                exclude: vec!["node-a".into()],
                unknown: 0
            }
        );
        observe(&mut t, "b", "b1", "node-b", 7);
        assert_eq!(
            t.first("c", "c1", 8),
            Decision::Trial {
                exclude: vec!["node-a".into(), "node-b".into()],
                unknown: 0
            }
        );
    }

    #[test]
    fn subsequent_free_job_invalidates_hint_without_waiting_and_refreshes_exactly() {
        let mut t = Intent::default();
        t.enqueue("a", 100);
        t.enqueue("b", 100);
        t.enqueue("c", 100);
        t.first("a", "a1", 1);
        observe(&mut t, "a", "a1", "node-a", 2);
        t.first("b", "b1", 3);
        observe(&mut t, "b", "b1", "node-b", 4);
        assert!(t.later_free("a", "a2"));
        assert_eq!(
            t.first("c", "c1", 5),
            Decision::Trial {
                exclude: vec!["node-b".into()],
                unknown: 1
            }
        );
        observe(&mut t, "a", "a2", "node-c", 6);
        let old = receipt("a", "a1");
        assert_eq!(
            t.observe(&old, &[pod(&old, "node-a")], 7),
            Observation::Stale
        );
        assert_eq!(t.hint("a"), Some("node-c"));
    }

    #[test]
    fn exact_create_and_single_owned_pod_are_required() {
        let mut t = Intent::default();
        t.enqueue("a", 100);
        t.enqueue("b", 100);
        t.first("a", "a1", 1);
        let r = receipt("a", "a1");
        assert_eq!(t.observe(&r, &[pod(&r, "node-a")], 2), Observation::Waiting);
        assert_eq!(t.created(&r, 3), Observation::Waiting);
        assert_eq!(t.observe(&r, &[], 4), Observation::Waiting);
        let mut pending = pod(&r, "node-a");
        pending.node = None;
        assert_eq!(t.observe(&r, &[pending], 5), Observation::Waiting);
        assert_eq!(t.first("b", "b1", 5), Decision::Wait);
        let mut other = pod(&r, "node-a");
        other.owner_uid = "different-job-uid".into();
        assert_eq!(t.observe(&r, &[other], 6), Observation::Unavailable);
        assert_eq!(t.first("b", "b1", 7), Decision::Ordinary);
        assert_eq!(t.hint("a"), None);
    }

    #[test]
    fn duplicate_pod_observation_or_late_conflict_disables_hints() {
        let mut t = Intent::default();
        t.enqueue("a", 100);
        t.first("a", "a1", 1);
        let r = receipt("a", "a1");
        t.created(&r, 2);
        let p = pod(&r, "node-a");
        assert_eq!(t.observe(&r, &[p.clone(), p], 3), Observation::Unavailable);

        let mut t = Intent::default();
        t.enqueue("a", 100);
        t.first("a", "a1", 1);
        observe(&mut t, "a", "a1", "node-a", 2);
        assert_eq!(
            t.observe(&r, &[pod(&r, "node-b")], 3),
            Observation::Unavailable
        );
        assert_eq!(t.hint("a"), None);
        assert!(!t.enqueue("b", 100));
    }

    #[test]
    fn deadline_expiration_is_not_a_claim_of_closure() {
        let mut t = Intent::default();
        t.enqueue("a", 10);
        t.enqueue("b", 20);
        t.first("a", "a1", 1);
        assert_eq!(t.first("b", "b1", 10), Decision::Ordinary);
        assert_eq!(t.created(&receipt("a", "a1"), 11), Observation::Unavailable);
        assert!(!t.enqueue("c", 30));
        assert_eq!(t.first("a", "a2", 12), Decision::Started);

        let mut t = Intent::default();
        t.enqueue("a", 10);
        assert_eq!(t.first("a", "a1", 10), Decision::Ordinary);
        assert!(!t.enqueue("b", 20));
    }

    #[test]
    fn cleanup_removes_hints_and_cancellation_abandons_gate() {
        let mut t = Intent::default();
        t.enqueue("a", 100);
        t.enqueue("b", 100);
        t.first("a", "a1", 1);
        observe(&mut t, "a", "a1", "node-a", 2);
        t.finish("a");
        assert_eq!(
            t.first("b", "b1", 3),
            Decision::Trial {
                exclude: vec![],
                unknown: 0
            }
        );
        t.finish("b");
        assert!(!t.enqueue("c", 100));
        assert_eq!(t.hint("a"), None);
        assert_eq!(Intent::default().hint("a"), None);
    }
    #[test]
    fn pending_pod_identity_must_not_change_and_first_is_never_spent_twice() {
        let mut t = Intent::default();
        t.enqueue("a", 100);
        t.enqueue("b", 100);
        t.first("a", "a1", 1);
        assert_eq!(t.first("a", "another", 2), Decision::Started);
        let r = receipt("a", "a1");
        t.created(&r, 2);
        let mut pending = pod(&r, "node-a");
        pending.node = None;
        assert_eq!(t.observe(&r, &[pending.clone()], 3), Observation::Waiting);
        pending.uid = "replacement-pod-uid".into();
        pending.node = Some("node-b".into());
        assert_eq!(t.observe(&r, &[pending], 4), Observation::Unavailable);
        assert_eq!(t.first("b", "b1", 5), Decision::Ordinary);
    }

    #[test]
    fn ambiguous_create_abandons_only_trial_hints() {
        let mut t = Intent::default();
        t.enqueue("a", 100);
        t.enqueue("b", 100);
        t.first("a", "a1", 1);
        t.abandon_first("a");
        assert_eq!(t.first("a", "another", 2), Decision::Started);
        assert_eq!(t.first("b", "b1", 2), Decision::Ordinary);
        assert_eq!(t.first("unselected", "ordinary", 3), Decision::Ordinary);
        assert_eq!(t.hint("a"), None);
    }

    #[test]
    fn unselected_callbacks_cannot_expire_or_disable_the_selected_gate() {
        let mut t = Intent::default();
        assert!(t.enqueue("a", 10));
        assert!(t.enqueue("b", 30));
        t.first("a", "a1", 1);
        assert_eq!(t.first("unselected", "a1", 20), Decision::Ordinary);
        assert!(!t.later_free("unselected", "a1"));
        let other = receipt("unselected", "a1");
        assert_eq!(t.created(&other, 20), Observation::Stale);
        assert_eq!(
            t.observe(&other, &[pod(&other, "node-other")], 20),
            Observation::Stale
        );
        t.abandon_first("unselected");
        t.finish("unselected");
        assert!(!t.disabled);
        assert_eq!(t.gate.as_deref(), Some("a"));
        assert_eq!(t.queue.front().map(String::as_str), Some("b"));
        // A selected callback still enforces the same absolute deadline.
        assert_eq!(t.created(&receipt("a", "a1"), 20), Observation::Unavailable);
        assert!(t.disabled);
    }
}
