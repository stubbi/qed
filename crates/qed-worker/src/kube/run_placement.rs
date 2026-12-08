//! Pure transition model for the default-off placement proposal. No executor uses it yet.
//! The eventual adapter must durably commit each transition and verify the readback proofs.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Trial capacity, within the existing quota's three admitted whole runs.
pub const MAX_RUNS: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    /// Initial Job: all excluded nodes must be impossible choices.
    Exclude(Vec<String>),
    /// Every subsequent Job of this run requires its reserved node.
    Require(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Fenced,
    Reconciling,
    Wait,
    InvalidState,
    Ambiguous,
    NotDrained,
}

/// The adapter must gather authoritative evidence; these flags are not inferred from a timer,
/// a lease expiry, an accepted delete request or a single object list.
#[derive(Debug, Clone, Copy)]
pub struct Reconciliation {
    pub writers_closed: bool,
    pub namespace_empty: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct GrantDrain {
    pub submission_closed: bool,
    pub job_absent: bool,
    pub pods_absent: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct RunDrain {
    pub volume_submission_closed: bool,
    pub jobs_absent: bool,
    pub pods_absent: bool,
    pub pvc_absent: bool,
}

#[derive(Debug, Clone)]
struct Grant {
    /// Immutable allocation identity; a new writer may read this old grant, not create another.
    writer: u64,
    job_uid: Option<String>,
    pod_uid: Option<String>,
    drained: bool,
}

#[derive(Debug, Clone)]
struct Reservation {
    node: Option<String>,
    draining: bool,
    /// A contradictory readback may imply a Job outside its allocated node. Block new unknowns.
    ambiguous: bool,
    grants: BTreeMap<String, Grant>,
}

/// Durable portion of the state. FIFO waiters have not received grants; after restart the
/// ordinary fair job admission queue provides new waiters.
#[derive(Debug, Clone)]
pub struct Snapshot {
    writer: u64,
    reservations: BTreeMap<String, Reservation>,
    /// The immutable grant/Job names already allocated, including fully drained runs.
    /// A durable adapter may replace these model tombstones with a never-reused sequence.
    used_grants: BTreeSet<String>,
}

pub struct Allocator {
    state: Snapshot,
    reconciling: bool,
    queue: VecDeque<String>,
}

impl Allocator {
    /// Even an empty store starts closed pending authoritative reconciliation of the prior
    /// writer and namespace. The model deliberately has no time-based escape.
    pub fn new(writer: u64) -> Self {
        Self {
            state: Snapshot {
                writer,
                reservations: BTreeMap::new(),
                used_grants: BTreeSet::new(),
            },
            reconciling: true,
            queue: VecDeque::new(),
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.state.clone()
    }

    /// A restarted writer abandons old attempts, preserving their reservations and grants
    /// until full drain. Never resume a previous writer's admission from a fresh memory map.
    pub fn restore(mut snapshot: Snapshot, writer: u64) -> Result<Self, Error> {
        if writer <= snapshot.writer {
            return Err(Error::Fenced);
        }
        if snapshot.used_grants.iter().any(String::is_empty) {
            return Err(Error::Ambiguous);
        }
        let mut nodes = BTreeSet::new();
        let mut unknown = 0;
        let mut grants = BTreeSet::new();
        let mut uids = BTreeSet::new();
        for reservation in snapshot.reservations.values_mut() {
            if let Some(node) = &reservation.node {
                if node.is_empty() || !nodes.insert(node.clone()) {
                    return Err(Error::Ambiguous);
                }
            } else {
                unknown += 1;
            }
            if reservation.grants.is_empty()
                || reservation.grants.iter().any(|(name, g)| {
                    !snapshot.used_grants.contains(name)
                        || !grants.insert(name.clone())
                        || g.writer > snapshot.writer
                        || (g.pod_uid.is_some() && g.job_uid.is_none())
                        || [g.job_uid.as_ref(), g.pod_uid.as_ref()]
                            .into_iter()
                            .flatten()
                            .any(|uid| uid.is_empty() || !uids.insert(uid.clone()))
                })
            {
                return Err(Error::Ambiguous);
            }
            reservation.draining = true;
        }
        if unknown > 1 || snapshot.reservations.len() > MAX_RUNS {
            return Err(Error::Ambiguous);
        }
        snapshot.writer = writer;
        Ok(Self {
            state: snapshot,
            reconciling: true,
            queue: VecDeque::new(),
        })
    }

    fn writer(&self, writer: u64) -> Result<(), Error> {
        if writer != self.state.writer {
            return Err(Error::Fenced);
        }
        Ok(())
    }

    fn ready(&self, writer: u64) -> Result<(), Error> {
        self.writer(writer)?;
        if self.reconciling {
            return Err(Error::Reconciling);
        }
        Ok(())
    }

    pub fn open(&mut self, writer: u64, proof: Reconciliation) -> Result<(), Error> {
        self.writer(writer)?;
        if !self.reconciling {
            return Err(Error::InvalidState);
        }
        if !proof.writers_closed || !proof.namespace_empty || !self.state.reservations.is_empty() {
            return Err(Error::NotDrained);
        }
        self.reconciling = false;
        Ok(())
    }

    pub fn enqueue(&mut self, writer: u64, run: &str) -> Result<(), Error> {
        self.ready(writer)?;
        if run.is_empty() || self.state.reservations.contains_key(run) {
            return Err(Error::InvalidState);
        }
        if !self.queue.iter().any(|queued| queued == run) {
            if self.queue.len() == MAX_RUNS {
                return Err(Error::Wait);
            }
            self.queue.push_back(run.into());
        }
        Ok(())
    }

    fn unused_grant(&self, grant: &str) -> bool {
        !grant.is_empty() && !self.state.used_grants.contains(grant)
    }

    fn grant(writer: u64) -> Grant {
        Grant {
            writer,
            job_uid: None,
            pod_uid: None,
            drained: false,
        }
    }

    /// FIFO initial assignment, one unknown node at a time. Return the complete exclusion list
    /// and retain the immutable grant before the caller may sign URLs or submit a Job.
    pub fn initial(&mut self, writer: u64, run: &str, grant: &str) -> Result<Placement, Error> {
        self.ready(writer)?;
        if self.state.reservations.contains_key(run) || !self.unused_grant(grant) {
            return Err(Error::InvalidState);
        }
        if self.queue.front().map(String::as_str) != Some(run)
            || self.state.reservations.len() >= MAX_RUNS
            || self
                .state
                .reservations
                .values()
                .any(|r| r.node.is_none() || r.ambiguous)
        {
            return Err(Error::Wait);
        }
        let excluded = self
            .state
            .reservations
            .values()
            .filter_map(|r| r.node.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self.queue.pop_front();
        self.state.used_grants.insert(grant.into());
        self.state.reservations.insert(
            run.into(),
            Reservation {
                node: None,
                draining: false,
                ambiguous: false,
                grants: [(grant.into(), Self::grant(writer))].into(),
            },
        );
        Ok(Placement::Exclude(excluded))
    }

    /// No run gap releases the reservation. A fresh immutable grant covers every subsequent Job.
    pub fn followup(&mut self, writer: u64, run: &str, grant: &str) -> Result<Placement, Error> {
        self.ready(writer)?;
        if !self.unused_grant(grant) {
            return Err(Error::InvalidState);
        }
        if self.state.reservations.get(run).is_none_or(|r| r.draining) {
            return Err(Error::InvalidState);
        }
        // With a contradictory placement its actual node is uncertain. Do not dispatch fresh
        // selected Jobs until cleanup resolves that ambiguity.
        if self.state.reservations.values().any(|r| r.ambiguous) {
            return Err(Error::Wait);
        }
        let reservation = self
            .state
            .reservations
            .get_mut(run)
            .ok_or(Error::InvalidState)?;
        let node = reservation.node.clone().ok_or(Error::Wait)?;
        reservation.grants.insert(grant.into(), Self::grant(writer));
        self.state.used_grants.insert(grant.into());
        Ok(Placement::Require(node))
    }

    /// The same Kubernetes UID cannot identify two retained allocations, or a Job and a Pod.
    /// Reopening all implicated grants keeps their old drain observations from authorizing reuse.
    /// Do not overwrite the originally recorded identities with the contradictory ones.
    fn check_uids(
        &mut self,
        run: &str,
        grant: &str,
        job_uid: &str,
        pod_uid: Option<&str>,
    ) -> Result<(), Error> {
        if !self
            .state
            .reservations
            .get(run)
            .is_some_and(|r| r.grants.contains_key(grant))
        {
            return Err(Error::InvalidState);
        }
        let job_uid = (!job_uid.is_empty()).then_some(job_uid);
        let pod_uid = pod_uid.filter(|uid| !uid.is_empty());
        let mut conflicts = BTreeSet::new();
        for (other_run, reservation) in &self.state.reservations {
            for (other_grant, g) in &reservation.grants {
                let same_grant = other_run == run && other_grant == grant;
                let duplicate_job = job_uid.is_some_and(|uid| {
                    (!same_grant && g.job_uid.as_deref() == Some(uid))
                        || g.pod_uid.as_deref() == Some(uid)
                });
                let duplicate_pod = pod_uid.is_some_and(|uid| {
                    (!same_grant && g.pod_uid.as_deref() == Some(uid))
                        || g.job_uid.as_deref() == Some(uid)
                });
                if duplicate_job || duplicate_pod {
                    conflicts.insert((other_run.clone(), other_grant.clone()));
                }
            }
        }
        if conflicts.is_empty() && job_uid.zip(pod_uid).is_none_or(|(job, pod)| job != pod) {
            return Ok(());
        }
        conflicts.insert((run.into(), grant.into()));
        for (run, grant) in conflicts {
            if let Some(reservation) = self.state.reservations.get_mut(&run)
                && let Some(g) = reservation.grants.get_mut(&grant)
            {
                g.drained = false;
                reservation.draining = true;
                reservation.ambiguous = true;
            }
        }
        Err(Error::Ambiguous)
    }

    /// A trusted adapter reads the exact allocated Job identity and UID. During restart this
    /// can record a late Job belonging to an old grant. It does not allow any new submission.
    pub fn created(
        &mut self,
        writer: u64,
        run: &str,
        grant: &str,
        job_uid: &str,
    ) -> Result<(), Error> {
        self.writer(writer)?;
        if job_uid.is_empty() {
            return Err(Error::Ambiguous);
        }
        self.check_uids(run, grant, job_uid, None)?;
        let reservation = self
            .state
            .reservations
            .get_mut(run)
            .ok_or(Error::InvalidState)?;
        let g = reservation
            .grants
            .get_mut(grant)
            .ok_or(Error::InvalidState)?;
        if g.drained || g.job_uid.as_ref().is_some_and(|uid| uid != job_uid) {
            g.drained = false;
            reservation.draining = true;
            reservation.ambiguous = true;
            return Err(Error::Ambiguous);
        }
        g.job_uid = Some(job_uid.into());
        Ok(())
    }

    /// Observe a Pod of an existing immutable grant while draining or reconciling.
    /// The current writer can read old grants; it cannot adopt them for new work.
    /// A new or contradictory observation invalidates prior absence and blocks new placement.
    /// Never replace the reserved node or the original observed identities during drain.
    pub fn observe_draining_assignment(
        &mut self,
        writer: u64,
        run: &str,
        grant: &str,
        job_uid: &str,
        pod_uid: &str,
        node: &str,
    ) -> Result<(), Error> {
        self.writer(writer)?;
        if !self.reconciling && self.state.reservations.get(run).is_none_or(|r| !r.draining) {
            return Err(Error::InvalidState);
        }
        self.check_uids(run, grant, job_uid, Some(pod_uid))?;
        let reservation = self
            .state
            .reservations
            .get_mut(run)
            .ok_or(Error::InvalidState)?;
        let g = reservation
            .grants
            .get_mut(grant)
            .ok_or(Error::InvalidState)?;
        let already_known = !g.drained
            && !job_uid.is_empty()
            && !pod_uid.is_empty()
            && !node.is_empty()
            && g.job_uid.as_deref() == Some(job_uid)
            && g.pod_uid.as_deref() == Some(pod_uid)
            && reservation.node.as_deref() == Some(node);
        if already_known {
            return Ok(());
        }
        g.drained = false;
        reservation.draining = true;
        reservation.ambiguous = true;
        Err(Error::Ambiguous)
    }

    /// Only report a Pod whose exact controller Job UID was verified by the adapter. Missing
    /// readback keeps the grant unresolved. A contradictory node or identity enters drain and
    /// blocks fresh allocations; it cannot replace a reserved node.
    pub fn assigned(
        &mut self,
        writer: u64,
        run: &str,
        grant: &str,
        job_uid: &str,
        pod_uid: &str,
        node: &str,
    ) -> Result<(), Error> {
        self.writer(writer)?;
        if self.reconciling || self.state.reservations.get(run).is_some_and(|r| r.draining) {
            // Even a caller using the active path cannot discard a late observation.
            self.observe_draining_assignment(writer, run, grant, job_uid, pod_uid, node)?;
            return Err(if self.reconciling {
                Error::Reconciling
            } else {
                Error::InvalidState
            });
        }
        self.check_uids(run, grant, job_uid, Some(pod_uid))?;
        let collision = self
            .state
            .reservations
            .iter()
            .any(|(id, r)| id != run && r.node.as_deref() == Some(node));
        let reservation = self
            .state
            .reservations
            .get_mut(run)
            .ok_or(Error::InvalidState)?;
        let g = reservation
            .grants
            .get_mut(grant)
            .ok_or(Error::InvalidState)?;
        if g.drained
            || g.job_uid
                .as_deref()
                .is_some_and(|old| !job_uid.is_empty() && old != job_uid)
            || g.pod_uid.as_ref().is_some_and(|uid| uid != pod_uid)
            || reservation
                .node
                .as_ref()
                .is_some_and(|prior| !node.is_empty() && prior != node)
            || collision
        {
            g.drained = false;
            reservation.draining = true;
            reservation.ambiguous = true;
            return Err(Error::Ambiguous);
        }
        if g.job_uid.is_none() || job_uid.is_empty() || pod_uid.is_empty() || node.is_empty() {
            return Err(Error::Ambiguous);
        }
        g.pod_uid = Some(pod_uid.into());
        reservation.node = Some(node.into());
        Ok(())
    }

    pub fn cancel(&mut self, writer: u64, run: &str) -> Result<(), Error> {
        self.writer(writer)?;
        self.queue.retain(|queued| queued != run);
        if let Some(reservation) = self.state.reservations.get_mut(run) {
            reservation.draining = true;
        }
        Ok(())
    }

    /// Mark the immutable grant retired only once no further submission is possible and exact
    /// Job and owned-Pod cleanup is established. Keep its identity until the entire run drains.
    pub fn grant_drained(
        &mut self,
        writer: u64,
        run: &str,
        grant: &str,
        proof: GrantDrain,
    ) -> Result<(), Error> {
        self.writer(writer)?;
        if !proof.submission_closed || !proof.job_absent || !proof.pods_absent {
            return Err(Error::NotDrained);
        }
        let reservation = self
            .state
            .reservations
            .get_mut(run)
            .ok_or(Error::InvalidState)?;
        let g = reservation
            .grants
            .get_mut(grant)
            .ok_or(Error::InvalidState)?;
        g.drained = true;
        Ok(())
    }

    /// Release capacity only after full drain, including every older immutable grant and the
    /// volume create authority. Expired deadlines and requested deletion are not sufficient.
    pub fn run_drained(&mut self, writer: u64, run: &str, proof: RunDrain) -> Result<(), Error> {
        self.writer(writer)?;
        let reservation = self
            .state
            .reservations
            .get(run)
            .ok_or(Error::InvalidState)?;
        if !reservation.draining {
            return Err(Error::InvalidState);
        }
        if !proof.volume_submission_closed
            || !proof.jobs_absent
            || !proof.pods_absent
            || !proof.pvc_absent
            || reservation.grants.values().any(|g| !g.drained)
        {
            return Err(Error::NotDrained);
        }
        self.state.reservations.remove(run);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open() -> Allocator {
        let mut a = Allocator::new(1);
        a.open(
            1,
            Reconciliation {
                writers_closed: true,
                namespace_empty: true,
            },
        )
        .unwrap();
        a
    }

    const GRANT_DRAINED: GrantDrain = GrantDrain {
        submission_closed: true,
        job_absent: true,
        pods_absent: true,
    };
    const RUN_DRAINED: RunDrain = RunDrain {
        volume_submission_closed: true,
        jobs_absent: true,
        pods_absent: true,
        pvc_absent: true,
    };

    fn first(a: &mut Allocator, run: &str, job: &str) -> Placement {
        a.enqueue(1, run).unwrap();
        a.initial(1, run, job).unwrap()
    }

    #[test]
    fn fairness_and_distinct_reservations_across_gaps() {
        let mut a = open();
        a.enqueue(1, "a").unwrap();
        a.enqueue(1, "b").unwrap();
        a.enqueue(1, "c").unwrap();
        assert_eq!(a.initial(1, "b", "b-first"), Err(Error::Wait));
        assert_eq!(a.initial(1, "a", "a-first"), Ok(Placement::Exclude(vec![])));
        assert_eq!(a.initial(1, "b", "b-first"), Err(Error::Wait));
        a.created(1, "a", "a-first", "job-a").unwrap();
        a.assigned(1, "a", "a-first", "job-a", "pod-a", "node-a")
            .unwrap();
        assert_eq!(
            a.initial(1, "b", "b-first"),
            Ok(Placement::Exclude(vec!["node-a".into()]))
        );
        a.created(1, "b", "b-first", "job-b").unwrap();
        a.assigned(1, "b", "b-first", "job-b", "pod-b", "node-b")
            .unwrap();
        assert_eq!(
            a.initial(1, "c", "c-first"),
            Ok(Placement::Exclude(vec!["node-a".into(), "node-b".into()]))
        );
        a.created(1, "c", "c-first", "job-c").unwrap();
        a.assigned(1, "c", "c-first", "job-c", "pod-c", "node-c")
            .unwrap();
        a.grant_drained(1, "a", "a-first", GRANT_DRAINED).unwrap();
        assert_eq!(
            a.followup(1, "a", "a-retry"),
            Ok(Placement::Require("node-a".into()))
        );
        a.enqueue(1, "d").unwrap();
        assert_eq!(a.initial(1, "d", "d-first"), Err(Error::Wait));
    }

    #[test]
    fn cancellation_keeps_unknown_grant_until_full_drain() {
        let mut a = open();
        first(&mut a, "a", "first");
        a.enqueue(1, "b").unwrap();
        a.enqueue(1, "c").unwrap();
        a.cancel(1, "b").unwrap();
        a.cancel(1, "a").unwrap();
        assert_eq!(a.initial(1, "c", "next"), Err(Error::Wait));
        assert_eq!(a.run_drained(1, "a", RUN_DRAINED), Err(Error::NotDrained));
        assert_eq!(
            a.grant_drained(
                1,
                "a",
                "first",
                GrantDrain {
                    submission_closed: false,
                    ..GRANT_DRAINED
                }
            ),
            Err(Error::NotDrained)
        );
        a.grant_drained(1, "a", "first", GRANT_DRAINED).unwrap();
        assert_eq!(
            a.run_drained(
                1,
                "a",
                RunDrain {
                    pvc_absent: false,
                    ..RUN_DRAINED
                }
            ),
            Err(Error::NotDrained)
        );
        assert_eq!(a.initial(1, "c", "next"), Err(Error::Wait));
        a.run_drained(1, "a", RUN_DRAINED).unwrap();
        assert_eq!(a.initial(1, "c", "next"), Ok(Placement::Exclude(vec![])));
    }

    #[test]
    fn assignment_requires_exact_grant_and_nonempty_readback() {
        let mut a = open();
        first(&mut a, "a", "first");
        assert_eq!(
            a.assigned(1, "a", "first", "job-a", "pod-a", "node-a"),
            Err(Error::Ambiguous)
        );
        a.created(1, "a", "first", "job-a").unwrap();
        assert_eq!(
            a.assigned(1, "a", "first", "job-a", "pod-a", ""),
            Err(Error::Ambiguous)
        );
        a.assigned(1, "a", "first", "job-a", "pod-a", "node-a")
            .unwrap();
        assert_eq!(
            a.followup(1, "a", "next"),
            Ok(Placement::Require("node-a".into()))
        );
        a.created(1, "a", "next", "job-next").unwrap();
        assert_eq!(
            a.assigned(1, "a", "next", "job-next", "pod-next", "node-b"),
            Err(Error::Ambiguous)
        );
        a.enqueue(1, "b").unwrap();
        assert_eq!(a.initial(1, "b", "b-first"), Err(Error::Wait));
        assert_eq!(a.followup(1, "a", "another"), Err(Error::InvalidState));
    }

    #[test]
    fn no_overlap_even_when_readback_disagrees_with_exclusions() {
        let mut a = open();
        first(&mut a, "a", "a-first");
        a.created(1, "a", "a-first", "job-a").unwrap();
        a.assigned(1, "a", "a-first", "job-a", "pod-a", "node-a")
            .unwrap();
        first(&mut a, "b", "b-first");
        a.created(1, "b", "b-first", "job-b").unwrap();
        assert_eq!(
            a.assigned(1, "b", "b-first", "job-b", "pod-b", "node-a"),
            Err(Error::Ambiguous)
        );
        a.enqueue(1, "c").unwrap();
        assert_eq!(a.initial(1, "c", "c-first"), Err(Error::Wait));
        a.grant_drained(1, "b", "b-first", GRANT_DRAINED).unwrap();
        a.run_drained(1, "b", RUN_DRAINED).unwrap();
        assert_eq!(
            a.initial(1, "c", "c-first"),
            Ok(Placement::Exclude(vec!["node-a".into()]))
        );
    }

    #[test]
    fn known_draining_node_is_still_excluded_and_late_objects_invalidate_drain() {
        let mut a = open();
        first(&mut a, "a", "first");
        a.created(1, "a", "first", "job-a").unwrap();
        a.assigned(1, "a", "first", "job-a", "pod-a", "node-a")
            .unwrap();
        a.cancel(1, "a").unwrap();
        assert_eq!(
            first(&mut a, "b", "b-first"),
            Placement::Exclude(vec!["node-a".into()])
        );
        a.grant_drained(1, "a", "first", GRANT_DRAINED).unwrap();
        assert_eq!(
            a.created(1, "a", "first", "late-job"),
            Err(Error::Ambiguous)
        );
        assert_eq!(a.run_drained(1, "a", RUN_DRAINED), Err(Error::NotDrained));
    }

    #[test]
    fn late_pod_after_grant_drain_blocks_new_placement_and_reopens_grant() {
        let mut a = open();
        first(&mut a, "a", "first");
        a.created(1, "a", "first", "job-a").unwrap();
        a.assigned(1, "a", "first", "job-a", "pod-a", "node-a")
            .unwrap();
        a.cancel(1, "a").unwrap();
        a.grant_drained(1, "a", "first", GRANT_DRAINED).unwrap();
        // A late Pod observation may contradict the old reserved node even after prior drain.
        assert_eq!(
            a.assigned(1, "a", "first", "job-a", "late-pod", "node-b"),
            Err(Error::Ambiguous)
        );
        a.enqueue(1, "b").unwrap();
        assert_eq!(a.initial(1, "b", "b-first"), Err(Error::Wait));
        assert_eq!(a.run_drained(1, "a", RUN_DRAINED), Err(Error::NotDrained));
        a.grant_drained(1, "a", "first", GRANT_DRAINED).unwrap();
        a.run_drained(1, "a", RUN_DRAINED).unwrap();
        assert_eq!(a.initial(1, "b", "b-first"), Ok(Placement::Exclude(vec![])));
    }

    #[test]
    fn late_pod_after_restart_reopens_old_grant() {
        let mut a = open();
        first(&mut a, "a", "first");
        a.created(1, "a", "first", "job-a").unwrap();
        a.assigned(1, "a", "first", "job-a", "pod-a", "node-a")
            .unwrap();
        a.cancel(1, "a").unwrap();
        a.grant_drained(1, "a", "first", GRANT_DRAINED).unwrap();
        let mut restored = Allocator::restore(a.snapshot(), 2).unwrap();
        assert_eq!(
            restored.assigned(1, "a", "first", "job-a", "pod-a", "node-a"),
            Err(Error::Fenced)
        );
        assert_eq!(
            restored.assigned(2, "a", "first", "job-a", "pod-a", "node-a"),
            Err(Error::Ambiguous)
        );
        assert_eq!(
            restored.run_drained(2, "a", RUN_DRAINED),
            Err(Error::NotDrained)
        );
    }

    #[test]
    fn passive_drain_readback_accepts_only_a_known_unretired_pod() {
        let mut a = open();
        first(&mut a, "a", "first");
        a.created(1, "a", "first", "job-a").unwrap();
        a.assigned(1, "a", "first", "job-a", "pod-a", "node-a")
            .unwrap();
        a.followup(1, "a", "late-followup").unwrap();
        a.created(1, "a", "late-followup", "job-b").unwrap();
        assert_eq!(
            a.observe_draining_assignment(1, "a", "first", "job-a", "pod-a", "node-a"),
            Err(Error::InvalidState)
        );
        a.cancel(1, "a").unwrap();
        assert_eq!(
            a.observe_draining_assignment(1, "a", "first", "job-a", "pod-a", "node-a"),
            Ok(())
        );
        assert_eq!(
            a.observe_draining_assignment(1, "a", "late-followup", "job-b", "new-pod", "node-a"),
            Err(Error::Ambiguous)
        );
        a.enqueue(1, "b").unwrap();
        assert_eq!(a.initial(1, "b", "second"), Err(Error::Wait));
    }

    #[test]
    fn grant_identity_is_never_reused_after_full_drain_or_restore() {
        let mut a = open();
        first(&mut a, "a", "first");
        a.cancel(1, "a").unwrap();
        a.grant_drained(1, "a", "first", GRANT_DRAINED).unwrap();
        a.run_drained(1, "a", RUN_DRAINED).unwrap();
        a.enqueue(1, "b").unwrap();
        assert_eq!(a.initial(1, "b", "first"), Err(Error::InvalidState));
        let mut restored = Allocator::restore(a.snapshot(), 2).unwrap();
        restored
            .open(
                2,
                Reconciliation {
                    writers_closed: true,
                    namespace_empty: true,
                },
            )
            .unwrap();
        restored.enqueue(2, "b").unwrap();
        assert_eq!(restored.initial(2, "b", "first"), Err(Error::InvalidState));
        assert_eq!(
            restored.initial(2, "b", "new-grant"),
            Ok(Placement::Exclude(vec![]))
        );
        restored.created(2, "b", "new-grant", "job-b").unwrap();
        restored
            .assigned(2, "b", "new-grant", "job-b", "pod-b", "node-b")
            .unwrap();
        assert_eq!(restored.followup(2, "b", "first"), Err(Error::InvalidState));
        let mut malformed = restored.snapshot();
        malformed.used_grants.remove("new-grant");
        assert!(matches!(
            Allocator::restore(malformed, 3),
            Err(Error::Ambiguous)
        ));
    }

    #[test]
    fn conflicting_identity_and_invalid_restored_snapshot_fail_closed() {
        let mut a = open();
        first(&mut a, "a", "first");
        a.created(1, "a", "first", "job-a").unwrap();
        assert_eq!(
            a.assigned(1, "a", "first", "other-job", "pod-a", "node-a"),
            Err(Error::Ambiguous)
        );
        a.enqueue(1, "b").unwrap();
        assert_eq!(a.initial(1, "b", "b-first"), Err(Error::Wait));
        let snapshot = a.snapshot();
        assert!(matches!(
            Allocator::restore(snapshot.clone(), 1),
            Err(Error::Fenced)
        ));
        let mut malformed = snapshot;
        malformed
            .reservations
            .insert("bad".into(), malformed.reservations["a"].clone());
        assert!(matches!(
            Allocator::restore(malformed, 2),
            Err(Error::Ambiguous)
        ));
    }

    #[test]
    fn duplicated_job_uid_quarantines_both_retained_grants() {
        let mut a = open();
        first(&mut a, "a", "a-first");
        a.created(1, "a", "a-first", "job-a").unwrap();
        a.assigned(1, "a", "a-first", "job-a", "pod-a", "node-a")
            .unwrap();
        a.cancel(1, "a").unwrap();
        a.grant_drained(1, "a", "a-first", GRANT_DRAINED).unwrap();
        first(&mut a, "b", "b-first");
        assert_eq!(a.created(1, "b", "b-first", "job-a"), Err(Error::Ambiguous));
        assert_eq!(a.run_drained(1, "a", RUN_DRAINED), Err(Error::NotDrained));
        a.enqueue(1, "c").unwrap();
        assert_eq!(a.initial(1, "c", "c-first"), Err(Error::Wait));
    }

    #[test]
    fn duplicated_pod_uid_quarantines_both_grants_even_during_drain() {
        let mut a = open();
        first(&mut a, "a", "a-first");
        a.created(1, "a", "a-first", "job-a").unwrap();
        a.assigned(1, "a", "a-first", "job-a", "pod-a", "node-a")
            .unwrap();
        a.cancel(1, "a").unwrap();
        a.grant_drained(1, "a", "a-first", GRANT_DRAINED).unwrap();
        first(&mut a, "b", "b-first");
        a.created(1, "b", "b-first", "job-b").unwrap();
        assert_eq!(
            a.assigned(1, "b", "b-first", "job-b", "pod-a", "node-b"),
            Err(Error::Ambiguous)
        );
        assert_eq!(a.run_drained(1, "a", RUN_DRAINED), Err(Error::NotDrained));
        a.grant_drained(1, "a", "a-first", GRANT_DRAINED).unwrap();
        a.grant_drained(1, "b", "b-first", GRANT_DRAINED).unwrap();
        assert_eq!(
            a.observe_draining_assignment(1, "b", "b-first", "job-b", "pod-a", "node-b"),
            Err(Error::Ambiguous)
        );
        assert_eq!(a.run_drained(1, "a", RUN_DRAINED), Err(Error::NotDrained));
        assert_eq!(a.run_drained(1, "b", RUN_DRAINED), Err(Error::NotDrained));
    }

    #[test]
    fn the_same_grant_cannot_alias_job_and_pod_and_another_grant_cannot_reuse_uid() {
        let mut a = open();
        first(&mut a, "a", "a-first");
        a.created(1, "a", "a-first", "job-a").unwrap();
        assert_eq!(
            a.assigned(1, "a", "a-first", "job-a", "job-a", "node-a"),
            Err(Error::Ambiguous)
        );
        assert_eq!(a.followup(1, "a", "unexpected"), Err(Error::InvalidState));

        let mut a = open();
        first(&mut a, "a", "a-first");
        a.created(1, "a", "a-first", "job-a").unwrap();
        a.assigned(1, "a", "a-first", "job-a", "pod-a", "node-a")
            .unwrap();
        a.followup(1, "a", "a-next").unwrap();
        assert_eq!(a.created(1, "a", "a-next", "pod-a"), Err(Error::Ambiguous));
        assert_eq!(a.followup(1, "a", "unexpected"), Err(Error::InvalidState));
    }

    #[test]
    fn restore_rejects_empty_or_duplicate_retained_uids() {
        let mut a = open();
        first(&mut a, "a", "a-first");
        a.created(1, "a", "a-first", "job-a").unwrap();
        a.assigned(1, "a", "a-first", "job-a", "pod-a", "node-a")
            .unwrap();
        first(&mut a, "b", "b-first");
        a.created(1, "b", "b-first", "job-b").unwrap();
        a.assigned(1, "b", "b-first", "job-b", "pod-b", "node-b")
            .unwrap();
        let snapshot = a.snapshot();
        for (job, pod) in [
            ("job-a", "pod-b"),
            ("job-b", "pod-a"),
            ("", "pod-b"),
            ("job-b", ""),
            ("job-b", "job-b"),
            ("pod-a", "pod-b"),
        ] {
            let mut broken = snapshot.clone();
            let grant = broken
                .reservations
                .get_mut("b")
                .unwrap()
                .grants
                .get_mut("b-first")
                .unwrap();
            grant.job_uid = Some(job.into());
            grant.pod_uid = Some(pod.into());
            assert!(
                matches!(Allocator::restore(broken, 2), Err(Error::Ambiguous)),
                "job={job:?}, pod={pod:?}"
            );
        }
    }

    #[test]
    fn restart_fences_old_writer_and_keeps_unresolved_grants() {
        let mut a = open();
        first(&mut a, "a", "first");
        let mut restored = Allocator::restore(a.snapshot(), 2).unwrap();
        assert_eq!(restored.enqueue(1, "b"), Err(Error::Fenced));
        assert_eq!(restored.enqueue(2, "b"), Err(Error::Reconciling));
        assert_eq!(
            restored.open(
                2,
                Reconciliation {
                    writers_closed: true,
                    namespace_empty: true
                }
            ),
            Err(Error::NotDrained)
        );
        // The old writer may still submit its allocated Job after losing the DB generation.
        assert_eq!(
            restored.grant_drained(
                2,
                "a",
                "first",
                GrantDrain {
                    submission_closed: false,
                    ..GRANT_DRAINED
                }
            ),
            Err(Error::NotDrained)
        );
        restored.created(2, "a", "first", "late-job").unwrap();
        restored
            .grant_drained(2, "a", "first", GRANT_DRAINED)
            .unwrap();
        restored.run_drained(2, "a", RUN_DRAINED).unwrap();
        assert_eq!(
            restored.open(
                2,
                Reconciliation {
                    writers_closed: false,
                    namespace_empty: true
                }
            ),
            Err(Error::NotDrained)
        );
        restored
            .open(
                2,
                Reconciliation {
                    writers_closed: true,
                    namespace_empty: true,
                },
            )
            .unwrap();
        restored.enqueue(2, "b").unwrap();
        assert_eq!(
            restored.initial(2, "b", "next"),
            Ok(Placement::Exclude(vec![]))
        );
    }
}
