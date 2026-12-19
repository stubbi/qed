//! A worker that takes up a run whose worker stopped (ADR 0053), on the fake cluster with
//! simulated steps: the step Jobs it keeps outlive the executor that made them, as pods outlive
//! their worker. A second executor on the same cluster, staging and journal is the next worker.

use std::sync::Arc;

use qed_core::db::jobs;
use qed_verify::telemetry::AdoptedFrom;
use uuid::Uuid;

use super::*;

/// A cluster whose step Jobs are kept, its first worker, and the journal they share.
fn adopting(step: fn(&Path) -> i32) -> (Setup, Arc<MemoryJournal>) {
    let mut setup = setup_simulated(step);
    let journal = Arc::new(MemoryJournal::default());
    setup.exec = worker(&setup, &journal, |_| {});
    (setup, journal)
}

/// Another worker on `setup`'s cluster, as the next pod of the Deployment.
fn worker(
    setup: &Setup,
    journal: &Arc<MemoryJournal>,
    adjust: impl FnOnce(&mut JobSettings),
) -> KubeExecutor {
    let mut settings = spec::test_settings(setup.dir.parent().unwrap());
    settings.max_output_bytes = 1 << 20;
    settings.chunk_bytes = 1 << 16;
    adjust(&mut settings);
    KubeExecutor::with(setup.cluster.clone(), setup.staging.clone(), settings)
        .unwrap()
        .with_journal(journal.clone(), 1800)
}

/// The run's directory as a new worker pod has it before the run starts: as `setup_simulated`
/// made it, with nothing a step wrote.
fn fresh_directory(setup: &Setup) {
    std::fs::remove_dir_all(&setup.dir).unwrap();
    for sub in ["in", "out"] {
        std::fs::create_dir_all(setup.dir.join(sub)).unwrap();
    }
    std::fs::write(
        setup.dir.join("in/QedSubmission.lean"),
        b"theorem x : True := trivial\n",
    )
    .unwrap();
}

/// The step Jobs made on the cluster, by name.
fn step_jobs(setup: &Setup) -> Vec<String> {
    setup
        .cluster
        .jobs
        .lock()
        .unwrap()
        .iter()
        .map(|j| j.metadata.name.clone().unwrap())
        .filter(|n| n.ends_with("-step"))
        .collect()
}

/// Wait until `n` kept step Jobs exist and have not ended.
async fn running(setup: &Setup, n: usize) {
    for _ in 0..500 {
        let live = setup
            .cluster
            .kept
            .lock()
            .unwrap()
            .values()
            .filter(|k| k.ended.borrow().is_none())
            .count();
        if live >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{n} step Jobs never ran");
}

fn adopted_from(out: &Outcome) -> Option<AdoptedFrom> {
    out.kubernetes_timing.as_ref().unwrap().attempts[0]
        .adopted
        .as_ref()
        .map(|a| a.from)
}

/// An attempt that ended is in the journal before its Job is deleted. A worker that takes the run
/// up uses it for the same step with the same inputs: no Job, and the outputs and the log as they
/// were. With other inputs the step runs again.
#[tokio::test]
async fn a_journaled_attempt_stands_only_for_the_same_inputs() {
    let (setup, journal) = adopting(writes_its_module);
    let (first, log) = run(&setup.exec, sh(&setup.dir, "true")).await;
    assert!(first.ok(), "{first:?}");
    assert_eq!(log, "the step ran\n");
    assert_eq!(journal.0.lock().unwrap().len(), 1);
    assert_eq!(step_jobs(&setup).len(), 1);
    assert!(
        setup.cluster.kept.lock().unwrap().is_empty(),
        "deleted once journaled"
    );

    // The worker stops; the next one takes the run up.
    fresh_directory(&setup);
    let next = worker(&setup, &journal, |_| {});
    assert_eq!(
        take_up(&next, &setup.dir, 1).await.unwrap(),
        Adopted::default()
    );
    let before = crate::metrics::steps_adopted("journal");
    let (again, log) = run(&next, sh(&setup.dir, "true")).await;
    assert!(again.ok(), "{again:?}");
    assert_eq!(log, "the step ran\n");
    assert_eq!(adopted_from(&again), Some(AdoptedFrom::Journal));
    assert_eq!(step_jobs(&setup).len(), 1, "no Job");
    assert_eq!(
        std::fs::read(setup.dir.join("out/out.olean")).unwrap(),
        b"compiled"
    );
    assert_eq!(
        (again.exit_code, again.wall_ms),
        (first.exit_code, first.wall_ms)
    );
    assert!(crate::metrics::steps_adopted("journal") > before);

    // Other inputs: the attempt is a new one.
    fresh_directory(&setup);
    std::fs::write(
        setup.dir.join("in/QedSubmission.lean"),
        b"theorem y : True := trivial\n",
    )
    .unwrap();
    let third = worker(&setup, &journal, |_| {});
    take_up(&third, &setup.dir, 2).await.unwrap();
    let (changed, _) = run(&third, sh(&setup.dir, "true")).await;
    assert!(changed.ok(), "{changed:?}");
    assert_eq!(adopted_from(&changed), None);
    assert_eq!(step_jobs(&setup).len(), 2, "a Job of its own");
}

/// Another verifier image, or another command, is another attempt.
#[tokio::test]
async fn a_journaled_attempt_stands_only_for_the_same_job() {
    let (setup, journal) = adopting(writes_its_module);
    let (first, _) = run(&setup.exec, sh(&setup.dir, "true")).await;
    assert!(first.ok(), "{first:?}");
    fresh_directory(&setup);
    let next = worker(&setup, &journal, |s| {
        s.image = format!("ghcr.io/stubbi/qed-verify@sha256:{}", "e".repeat(64));
    });
    take_up(&next, &setup.dir, 1).await.unwrap();
    let (again, _) = run(&next, sh(&setup.dir, "true")).await;
    assert_eq!(adopted_from(&again), None, "another image");
    fresh_directory(&setup);
    let third = worker(&setup, &journal, |_| {});
    take_up(&third, &setup.dir, 2).await.unwrap();
    let (other, _) = run(&third, sh(&setup.dir, "true ")).await;
    assert_eq!(adopted_from(&other), None, "another command");
    assert_eq!(step_jobs(&setup).len(), 3);
}

/// A journal entry whose log or archive in the staging bucket is not the one it names is not
/// used: the step runs again, and what it wrote is its own.
#[tokio::test]
async fn a_journal_entry_whose_files_changed_is_not_used() {
    for tamper in ["journal/", "-out/000000"] {
        let (setup, journal) = adopting(writes_its_module);
        let (first, _) = run(&setup.exec, sh(&setup.dir, "true")).await;
        assert!(first.ok(), "{first:?}");
        {
            let mut objects = setup.staging.0.lock().unwrap();
            let key = objects
                .keys()
                .find(|k| k.contains(tamper))
                .cloned()
                .unwrap_or_else(|| panic!("no {tamper} in {:?}", objects.keys()));
            objects.get_mut(&key).unwrap().push(b'!');
        }
        fresh_directory(&setup);
        let next = worker(&setup, &journal, |_| {});
        take_up(&next, &setup.dir, 1).await.unwrap();
        let (again, _) = run(&next, sh(&setup.dir, "true")).await;
        assert!(again.ok(), "{tamper}: {again:?}");
        assert_eq!(adopted_from(&again), None, "{tamper}");
        assert_eq!(step_jobs(&setup).len(), 2, "{tamper}");
        assert_eq!(
            std::fs::read(setup.dir.join("out/out.olean")).unwrap(),
            b"compiled"
        );
    }
}

/// A step Job that still runs when its worker stops is followed by the next worker's step with
/// the same identity: one Job, its log and its outputs.
#[tokio::test]
async fn a_step_job_that_outlives_its_worker_is_followed() {
    let (setup, journal) = adopting(writes_its_module);
    setup.cluster.held.send_replace(vec!["/bin/sh".into()]);
    tokio::select! {
        r = run(&setup.exec, sh(&setup.dir, "true")) => panic!("the step ended: {r:?}"),
        () = running(&setup, 1) => {}
    }
    // The worker stopped while its step ran.
    fresh_directory(&setup);
    let next = worker(&setup, &journal, |_| {});
    let adopted = take_up(&next, &setup.dir, 1).await.unwrap();
    assert_eq!(
        adopted,
        Adopted {
            kept: 1,
            removed: 0
        }
    );
    let before = crate::metrics::steps_adopted("job");
    let release = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        setup.cluster.held.send_replace(vec![]);
    };
    let ((out, log), ()) = tokio::join!(run(&next, sh(&setup.dir, "true")), release);
    assert!(out.ok(), "{out:?}");
    assert_eq!(log, "the step ran\n");
    assert_eq!(adopted_from(&out), Some(AdoptedFrom::Job));
    assert_eq!(step_jobs(&setup).len(), 1, "one Job");
    assert_eq!(
        std::fs::read(setup.dir.join("out/out.olean")).unwrap(),
        b"compiled"
    );
    assert!(crate::metrics::steps_adopted("job") > before);
    assert_eq!(
        journal.0.lock().unwrap().len(),
        1,
        "journaled once it ended"
    );
    assert!(setup.cluster.kept.lock().unwrap().is_empty());
    next.finish(&setup.dir).await;
}

/// A followed step Job that did not exit 0 runs again: its verdict may rest on its log, and a Job
/// followed late may have lost the start of it.
#[tokio::test]
async fn a_followed_step_job_that_failed_runs_again() {
    let (setup, journal) = adopting(fails_to_compile);
    setup.cluster.held.send_replace(vec!["/bin/sh".into()]);
    tokio::select! {
        r = run(&setup.exec, sh(&setup.dir, "true")) => panic!("the step ended: {r:?}"),
        () = running(&setup, 1) => {}
    }
    fresh_directory(&setup);
    let next = worker(&setup, &journal, |_| {});
    assert_eq!(take_up(&next, &setup.dir, 1).await.unwrap().kept, 1);
    setup.cluster.held.send_replace(vec![]);
    let (out, _) = run(&next, sh(&setup.dir, "true")).await;
    assert_eq!(out.exit_code, Some(1));
    assert_eq!(adopted_from(&out), None);
    assert_eq!(step_jobs(&setup).len(), 2, "it ran again");
    // Its own attempt is in the journal: it was followed from the start.
    assert_eq!(journal.0.lock().unwrap().len(), 1);
}

/// A step Job the stopped worker left that no step of the next worker matches is deleted before
/// anything is copied onto the paths it uses, and the step runs as a new attempt.
#[tokio::test]
async fn a_step_job_for_other_inputs_is_deleted_before_the_step_runs() {
    let (setup, journal) = adopting(writes_its_module);
    setup.cluster.held.send_replace(vec!["/bin/sh".into()]);
    tokio::select! {
        r = run(&setup.exec, sh(&setup.dir, "true")) => panic!("the step ended: {r:?}"),
        () = running(&setup, 1) => {}
    }
    let left = step_jobs(&setup);
    fresh_directory(&setup);
    std::fs::write(
        setup.dir.join("in/QedSubmission.lean"),
        b"theorem y : True := trivial\n",
    )
    .unwrap();
    let next = worker(&setup, &journal, |_| {});
    assert_eq!(take_up(&next, &setup.dir, 1).await.unwrap().kept, 1);
    setup.cluster.held.send_replace(vec![]);
    let (out, _) = run(&next, sh(&setup.dir, "true")).await;
    assert!(out.ok(), "{out:?}");
    assert_eq!(adopted_from(&out), None);
    assert!(
        setup.cluster.deleted.lock().unwrap().contains(&left[0]),
        "{left:?}"
    );
    assert_eq!(step_jobs(&setup).len(), 2);
}

/// Jobs of the run that are not step Jobs with an identity, such as a copy, are deleted when the
/// run is taken up; step Jobs no step took up are deleted when it ends.
#[tokio::test]
async fn what_no_step_takes_up_is_deleted() {
    let (setup, journal) = adopting(writes_its_module);
    setup.cluster.held.send_replace(vec!["/bin/sh".into()]);
    tokio::select! {
        r = run(&setup.exec, sh(&setup.dir, "true")) => panic!("the step ended: {r:?}"),
        () = running(&setup, 1) => {}
    }
    let left = step_jobs(&setup);
    let next = worker(&setup, &journal, |_| {});
    assert_eq!(take_up(&next, &setup.dir, 1).await.unwrap().kept, 1);
    // The run ends before any step: its Jobs go.
    next.finish(&setup.dir).await;
    assert!(setup.cluster.kept.lock().unwrap().is_empty());
    assert!(setup.cluster.deleted.lock().unwrap().contains(&left[0]));
}

/// A worker whose lease may have run out makes no Job and deletes nothing of the run: the next
/// worker may have it.
#[tokio::test]
async fn a_worker_whose_lease_may_have_run_out_leaves_the_run_alone() {
    let (setup, _journal) = adopting(writes_its_module);
    let fence = Fence::new(120);
    let _registered = setup.exec.fence(&setup.dir, fence.clone()).unwrap();
    let (ok, _) = run(&setup.exec, sh(&setup.dir, "true")).await;
    assert!(ok.ok(), "{ok:?}");
    fence.revoke();
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let refused = setup.exec.run(sh(&setup.dir, "true"), tx).await;
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(step_jobs(&setup).len(), 1);
    setup.exec.finish(&setup.dir).await;
    assert!(
        !setup
            .cluster
            .deleted
            .lock()
            .unwrap()
            .iter()
            .any(|d| d.starts_with("qed-run-")),
        "the volume stays"
    );
    // A fence that was not renewed within the lease, less its slack, does not hold either.
    assert!(!Fence::new(0).holds());
}

/// A fence ends ten seconds before the lease could, or a quarter of a lease shorter than forty
/// seconds, counted from when the claim was asked for.
#[test]
fn a_fence_ends_shortly_before_its_lease() {
    let ago = |d: Duration| {
        Instant::now()
            .checked_sub(d)
            .expect("the clock ran that long")
    };
    assert!(
        Fence::since(120, ago(Duration::from_secs(109))).holds(),
        "within 110 s"
    );
    let late = Fence::since(120, ago(Duration::from_secs(111)));
    assert!(!late.holds(), "past 110 s");
    late.renewed(Instant::now());
    assert!(late.holds(), "a renewal counts from when it was sent");
    assert!(
        !Fence::since(2, ago(Duration::from_millis(1600))).holds(),
        "a quarter of two seconds"
    );
}

/// A run's step Job left without an identity, as a copy would be: the next worker deletes it.
fn without_identity(setup: &Setup) {
    for k in setup.cluster.kept.lock().unwrap().values_mut() {
        k.job
            .metadata
            .annotations
            .get_or_insert_with(Default::default)
            .remove("qed.so/identity");
    }
}

/// A lease that runs out while the run is adopted, as a deletion waits: the adoption fails, so the
/// run is abandoned and nothing of it runs on, and the run is free for the next claim to take up.
#[tokio::test]
async fn a_lease_that_runs_out_during_adoption_fails_it() {
    let (setup, journal) = adopting(writes_its_module);
    setup.cluster.held.send_replace(vec!["/bin/sh".into()]);
    tokio::select! {
        r = run(&setup.exec, sh(&setup.dir, "true")) => panic!("the step ended: {r:?}"),
        () = running(&setup, 1) => {}
    }
    without_identity(&setup);
    fresh_directory(&setup);
    let next = worker(&setup, &journal, |_| {});
    // The claim's lease of two seconds runs out while the deletion takes three.
    *setup.cluster.remove_takes.lock().unwrap() = Duration::from_secs(3);
    let short = next.fence(&setup.dir, Fence::new(2)).unwrap();
    let failed = next.adopt(&short, 1).await;
    assert!(
        format!("{:#}", failed.unwrap_err()).contains("may have run out"),
        "the adoption outlived its lease"
    );
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    assert!(next.run(sh(&setup.dir, "true"), tx).await.is_err());
    drop(short);
    // The next claim of the job, by this worker, takes the run up as it is now.
    *setup.cluster.remove_takes.lock().unwrap() = Duration::ZERO;
    let adopted = take_up(&next, &setup.dir, 2).await.unwrap();
    assert_eq!(adopted, Adopted::default(), "the copy is gone");
}

/// While a task of this worker has a run, under a claim whose lease ran out, a later claim of the
/// same job on this worker cannot fence the run, so it cannot take it up either: the task before
/// it keeps its own registration, whose fence no longer holds, and changes nothing more. Once that
/// task dropped its registration, the later claim takes the run up.
#[tokio::test]
async fn a_later_claim_on_the_same_worker_waits_for_the_task_before_it() {
    let (setup, journal) = adopting(writes_its_module);
    setup.cluster.held.send_replace(vec!["/bin/sh".into()]);
    tokio::select! {
        r = run(&setup.exec, sh(&setup.dir, "true")) => panic!("the step ended: {r:?}"),
        () = running(&setup, 1) => {}
    }
    let left = step_jobs(&setup);
    fresh_directory(&setup);
    let next = worker(&setup, &journal, |_| {});
    let first = next.fence(&setup.dir, Fence::new(120)).unwrap();
    assert_eq!(next.adopt(&first, 1).await.unwrap().kept, 1);
    // Its lease runs out; the job is claimed again by this worker.
    first.fence().revoke();
    let refused = next.fence(&setup.dir, Fence::new(120));
    assert!(
        format!("{:#}", refused.err().unwrap()).contains("another task's"),
        "the run is the first task's"
    );
    // The first task still sees its own fence, which no longer holds.
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    assert!(next.run(sh(&setup.dir, "true"), tx).await.is_err());
    next.finish(&setup.dir).await;
    assert!(
        !setup.cluster.deleted.lock().unwrap().contains(&left[0]),
        "its orphan stays for the claim that takes the run up"
    );
    drop(first);
    // Then the later claim takes the run up, with the Job the stopped worker left.
    fresh_directory(&setup);
    let later = next.fence(&setup.dir, Fence::new(120)).unwrap();
    assert_eq!(next.adopt(&later, 2).await.unwrap().kept, 1);
    setup.cluster.held.send_replace(vec![]);
    let (out, _) = run(&next, sh(&setup.dir, "true")).await;
    assert!(out.ok(), "{out:?}");
    assert_eq!(adopted_from(&out), Some(AdoptedFrom::Job));
    next.finish(&setup.dir).await;
}

/// A task stalls between fencing its run and its first step, with nothing made of the run yet,
/// while its claim's lease runs out; the lease expiry suspends the run and this worker claims the
/// job again. The later claim cannot fence the run while the stalled task holds its registration,
/// so it neither takes the run up nor makes its directory. The stalled task then makes no Job,
/// takes nothing the later claim took up, and deletes nothing of the run. Once its registration is
/// gone, the later claim takes the run up and runs it to its end alone (ADR 0053, decision 10).
#[tokio::test]
async fn a_stalled_task_neither_joins_nor_ends_the_later_claims_run() {
    let (setup, journal) = adopting(writes_its_module);
    // A step Job an earlier worker left, still running.
    setup.cluster.held.send_replace(vec!["/bin/sh".into()]);
    tokio::select! {
        r = run(&setup.exec, sh(&setup.dir, "true")) => panic!("the step ended: {r:?}"),
        () = running(&setup, 1) => {}
    }
    let left = step_jobs(&setup);
    fresh_directory(&setup);
    let next = worker(&setup, &journal, |_| {});
    let stalled = next.fence(&setup.dir, Fence::new(120)).unwrap();
    stalled.fence().revoke();
    // The later claim of the job on this worker.
    let refused = next.fence(&setup.dir, Fence::new(120));
    assert!(
        format!("{:#}", refused.err().unwrap()).contains("another task's"),
        "the stalled task still has the run"
    );
    // The stalled task goes on: it makes nothing, and its end deletes nothing.
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    assert!(next.run(sh(&setup.dir, "true"), tx).await.is_err());
    assert_eq!(step_jobs(&setup), left);
    next.finish(&setup.dir).await;
    drop(stalled);
    let deleted = setup.cluster.deleted.lock().unwrap().clone();
    assert!(
        !deleted
            .iter()
            .any(|d| d.starts_with("qed-run-") || left.contains(d)),
        "{deleted:?}"
    );
    // Then the later claim takes the run up from a directory of its own making.
    fresh_directory(&setup);
    let later = next.fence(&setup.dir, Fence::new(120)).unwrap();
    assert_eq!(next.adopt(&later, 1).await.unwrap().kept, 1);
    setup.cluster.held.send_replace(vec![]);
    let (out, _) = run(&next, sh(&setup.dir, "true")).await;
    assert!(out.ok(), "{out:?}");
    assert_eq!(adopted_from(&out), Some(AdoptedFrom::Job));
    assert_eq!(step_jobs(&setup), left, "the one Job, followed");
    next.finish(&setup.dir).await;
    drop(later);
    assert!(
        setup
            .cluster
            .deleted
            .lock()
            .unwrap()
            .iter()
            .any(|d| d.starts_with("qed-run-")),
        "the later claim removes its run's volume"
    );
}

/// A registration's run is the task's own: a step of a run taken up under another registration,
/// or a run left by one, is not used, and what was taken up under another is not taken.
#[tokio::test]
async fn a_step_uses_only_what_was_made_under_its_runs_registration() {
    let (setup, journal) = adopting(writes_its_module);
    setup.cluster.held.send_replace(vec!["/bin/sh".into()]);
    tokio::select! {
        r = run(&setup.exec, sh(&setup.dir, "true")) => panic!("the step ended: {r:?}"),
        () = running(&setup, 1) => {}
    }
    fresh_directory(&setup);
    let next = worker(&setup, &journal, |_| {});
    let first = next.fence(&setup.dir, Fence::new(120)).unwrap();
    assert_eq!(next.adopt(&first, 1).await.unwrap().kept, 1);
    // The registration ends without the run being started: what it took up goes with it.
    drop(first);
    let later = next.fence(&setup.dir, Fence::new(120)).unwrap();
    assert_eq!(next.adopt(&later, 2).await.unwrap().kept, 1);
    setup.cluster.held.send_replace(vec![]);
    let (out, _) = run(&next, sh(&setup.dir, "true")).await;
    assert!(out.ok(), "{out:?}");
    assert_eq!(adopted_from(&out), Some(AdoptedFrom::Job));
    next.finish(&setup.dir).await;
    drop(later);
}

/// A step Job left for which the run has no room is deleted when the run's first step starts,
/// and the paths it reads and writes stay held until it is gone: no copy onto the volume changes
/// them while its pod may still run (ADR 0053, decision 8).
#[tokio::test]
async fn an_orphan_without_room_holds_its_paths_until_it_is_gone() {
    let (setup, journal) = adopting(writes_its_module);
    // Room for one of the two Jobs a stopped worker left running, and a smaller step.
    let next = worker(&setup, &journal, |s| {
        s.run_memory = "21Gi".into();
        s.step_memory = "4Gi".into();
    });
    let registered = next.fence(&setup.dir, Fence::new(120)).unwrap();
    let left = ["qed-left-0001-step", "qed-left-0002-step"];
    let orphan = |name: &str, writes: &str| crate::kube::adopt::Orphan {
        name: name.into(),
        uid: uid_of(name),
        identity: "0".repeat(64),
        seq: 1,
        reads: vec!["in".into()],
        writes: vec![writes.into()],
        reservation: 14 << 30,
        node: "node-a".into(),
        ended: false,
        held_mib: None,
        live: false,
        hold: None,
    };
    next.pending.lock().unwrap().insert(
        setup.dir.clone(),
        crate::kube::adopt::Pending {
            generation: 1,
            orphans: vec![orphan(left[0], "a"), orphan(left[1], "b")],
            fence: Some(registered.fence().clone()),
        },
    );
    *setup.cluster.remove_takes.lock().unwrap() = Duration::from_millis(300);
    let step = run(&next, sh(&setup.dir, "true"));
    tokio::pin!(step);
    let mut held_while_removed = 0;
    let (out, _) = loop {
        tokio::select! {
            out = &mut step => break out,
            () = tokio::time::sleep(Duration::from_millis(20)) => {
                let run = next.runs.lock().unwrap().get(&setup.dir).cloned();
                let deleted = setup.cluster.deleted.lock().unwrap().clone();
                if let Some(run) = run
                    && !deleted.contains(&left[1].to_string())
                {
                    let holds = run.steps.reading_holds();
                    assert!(
                        holds.iter().any(|(_, held, _)| held == left[1]),
                        "the Job without room is held while it may run: {holds:?}"
                    );
                    held_while_removed += 1;
                }
            }
        }
    };
    assert!(held_while_removed > 0, "the deletion was seen");
    assert!(out.ok(), "{out:?}");
    assert!(
        setup
            .cluster
            .deleted
            .lock()
            .unwrap()
            .contains(&left[1].to_string()),
        "the Job without room was deleted"
    );
    next.finish(&setup.dir).await;
    drop(registered);
}

/// What the executor holds of a run made under a registration goes with it: a task that stops
/// without finishing leaves the run's Jobs and volume in the cluster, and the next registration
/// of the run on this worker starts from nothing of it.
#[tokio::test]
async fn a_dropped_registration_takes_what_was_made_under_it() {
    let (setup, journal) = adopting(writes_its_module);
    let next = worker(&setup, &journal, |_| {});
    let first = next.fence(&setup.dir, Fence::new(120)).unwrap();
    let (out, _) = run(&next, sh(&setup.dir, "true")).await;
    assert!(out.ok(), "{out:?}");
    assert!(
        next.fence(&setup.dir, Fence::new(120)).is_err(),
        "the run is the first task's"
    );
    drop(first);
    let deleted = setup.cluster.deleted.lock().unwrap().clone();
    assert!(
        !deleted.iter().any(|d| d.starts_with("qed-run-")),
        "{deleted:?}"
    );
    let again = next.fence(&setup.dir, Fence::new(120)).unwrap();
    let (out, _) = run(&next, sh(&setup.dir, "true")).await;
    assert!(out.ok(), "{out:?}");
    drop(again);
}

/// A step Job is followed only for the identity of its own spec, as the API server stores it:
/// one whose command was changed after it was made, or whose identity annotation names another
/// step, is deleted when the run is taken up. One whose annotation was made for its changed spec
/// is kept, but no step has that identity: the step that would write what it writes deletes it and
/// runs as a new attempt.
#[tokio::test]
async fn a_step_job_is_followed_only_for_the_identity_of_its_own_spec() {
    for tamper in ["command", "annotation", "both"] {
        let (setup, journal) = adopting(writes_its_module);
        setup.cluster.held.send_replace(vec!["/bin/sh".into()]);
        tokio::select! {
            r = run(&setup.exec, sh(&setup.dir, "true")) => panic!("the step ended: {r:?}"),
            () = running(&setup, 1) => {}
        }
        let left = step_jobs(&setup);
        {
            let mut kept = setup.cluster.kept.lock().unwrap();
            let k = kept.values_mut().next().unwrap();
            if tamper != "annotation" {
                let pod = k.job.spec.as_mut().unwrap().template.spec.as_mut().unwrap();
                pod.containers[0].command = Some(
                    ["/bin/sh", "-c", "echo compiled > out.olean"]
                        .map(String::from)
                        .to_vec(),
                );
            }
            let stored = k.job.clone();
            let a = k.job.metadata.annotations.as_mut().unwrap();
            let identity = match tamper {
                "annotation" => "0".repeat(64),
                "both" => {
                    let name = stored.metadata.name.clone().unwrap();
                    let seq: u32 = name.split('-').nth(2).unwrap().parse().unwrap();
                    let spec = crate::kube::adopt::identity_spec(
                        &stored_spec(&stored, &uid_of(&name)),
                        &name,
                        &uid_of(&name),
                        seq,
                        true,
                    )
                    .unwrap();
                    crate::kube::adopt::identity_of(&spec, &a["qed.so/inputs-sha256"]).unwrap()
                }
                _ => a["qed.so/identity"].clone(),
            };
            a.insert("qed.so/identity".into(), identity);
        }
        fresh_directory(&setup);
        let next = worker(&setup, &journal, |_| {});
        let adopted = take_up(&next, &setup.dir, 1).await.unwrap();
        let kept = usize::from(tamper == "both");
        assert_eq!(
            adopted,
            Adopted {
                kept,
                removed: 1 - kept
            },
            "{tamper}"
        );
        setup.cluster.held.send_replace(vec![]);
        let (out, _) = run(&next, sh(&setup.dir, "true")).await;
        assert!(out.ok(), "{tamper}: {out:?}");
        assert_eq!(adopted_from(&out), None, "{tamper}");
        assert!(
            setup.cluster.deleted.lock().unwrap().contains(&left[0]),
            "{tamper}"
        );
        assert_eq!(step_jobs(&setup).len(), 2, "{tamper}: a Job of its own");
    }
}

/// A step that reads `in` and writes `extra`, as no other step of these tests does.
fn reads_in(dir: &Path) -> Command {
    std::fs::create_dir_all(dir.join("extra")).unwrap();
    Command {
        argv: vec!["/usr/bin/env".into(), "true".into()],
        cwd: dir.join("extra"),
        rw: vec![dir.join("extra")],
        ..sh(dir, "")
    }
}

/// Copies onto the run's volume as the cluster ran them, by name.
fn copies_in(setup: &Setup) -> usize {
    setup
        .cluster
        .jobs
        .lock()
        .unwrap()
        .iter()
        .filter(|j| j.metadata.name.as_deref().unwrap().ends_with("-in"))
        .count()
}

/// A step Job a stopped worker left that only reads what another step reads stays, and that
/// step's copy onto the volume waits until no pod reads the paths it would clear and copy again:
/// the Job is followed by its own step, with what it read unchanged.
#[tokio::test]
async fn a_copy_waits_for_a_step_job_that_reads_the_same_inputs() {
    let (setup, journal) = adopting(writes_its_module);
    setup.cluster.held.send_replace(vec!["/bin/sh".into()]);
    tokio::select! {
        r = run(&setup.exec, sh(&setup.dir, "true")) => panic!("the step ended: {r:?}"),
        () = running(&setup, 1) => {}
    }
    let left = step_jobs(&setup);
    fresh_directory(&setup);
    // Room for the Job left and one step more.
    let next = worker(&setup, &journal, |s| s.run_memory = "28Gi".into());
    assert_eq!(take_up(&next, &setup.dir, 1).await.unwrap().kept, 1);
    let before = copies_in(&setup);
    let other = run(&next, reads_in(&setup.dir));
    tokio::pin!(other);
    tokio::select! {
        r = &mut other => panic!("the copy did not wait: {r:?}"),
        () = tokio::time::sleep(Duration::from_millis(300)) => {}
    }
    assert_eq!(
        copies_in(&setup),
        before,
        "nothing copied while the Job reads `in`"
    );
    assert!(
        !setup.cluster.deleted.lock().unwrap().contains(&left[0]),
        "a Job that only shares what it reads stays"
    );
    // Its own step follows it; once it ended, the other step copies and runs.
    let release = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        setup.cluster.held.send_replace(vec![]);
    };
    let ((own, _), (other, _), ()) =
        tokio::join!(run(&next, sh(&setup.dir, "true")), other, release);
    assert!(own.ok() && other.ok(), "{own:?} {other:?}");
    assert_eq!(adopted_from(&own), Some(AdoptedFrom::Job));
    assert!(copies_in(&setup) > before, "then it copied");
    next.finish(&setup.dir).await;
}

/// The journal keeps how an attempt's pod ended as the API server said, and the worker that takes
/// the run up reads that itself: what the worker that ran it made of it is not in the entry. An
/// entry of the format before is not read: its attempt runs again.
#[tokio::test]
async fn a_journaled_attempt_is_read_by_the_worker_that_counts_it() {
    for (exit_code, format) in [(1, "qed.step-journal/v2"), (0, "qed.step-journal/v1")] {
        let (setup, journal) = adopting(writes_its_module);
        let (first, _) = run(&setup.exec, sh(&setup.dir, "true")).await;
        assert!(first.ok(), "{first:?}");
        {
            let mut entries = journal.0.lock().unwrap();
            let entry = entries.values_mut().next().unwrap();
            assert_eq!(entry["format"], "qed.step-journal/v2");
            let ended = &mut entry["outcome"];
            assert!(ended.get("exit_code").is_none(), "{ended}");
            let terminated = &mut ended["status"]["containerStatuses"][0]["state"]["terminated"];
            assert_eq!(terminated["exitCode"], 0);
            // As if its pod had ended otherwise than its worker read it.
            terminated["exitCode"] = exit_code.into();
            entry["format"] = format.into();
        }
        fresh_directory(&setup);
        let next = worker(&setup, &journal, |_| {});
        take_up(&next, &setup.dir, 1).await.unwrap();
        let (again, _) = run(&next, sh(&setup.dir, "true")).await;
        assert_eq!(again.exit_code, Some(exit_code), "{format}");
        if format == crate::kube::adopt::ENTRY_FORMAT {
            assert_eq!(adopted_from(&again), Some(AdoptedFrom::Journal));
            assert_eq!(step_jobs(&setup).len(), 1, "no Job");
        } else {
            assert_eq!(adopted_from(&again), None, "{format}");
            assert_eq!(step_jobs(&setup).len(), 2, "{format}: a Job of its own");
        }
    }
}

/// A step that ends at once and writes nothing.
fn ends_at_once(_: &Path) -> i32 {
    0
}

/// A worker on `setup`'s cluster and `pool`, as `QED_EXECUTOR=kube` makes it: its executor keeps
/// step Jobs, journals them in `pool`, and adopts them for `QED_ADOPT_SECS` (1,800 by default).
fn app_on(setup: &Setup, pool: &sqlx::PgPool, worker: &str) -> Arc<crate::app::App> {
    let root = setup._root.path();
    let mut settings = spec::test_settings(&root.join("work"));
    settings.max_output_bytes = 1 << 20;
    settings.chunk_bytes = 1 << 16;
    let k = Arc::new(
        KubeExecutor::with(setup.cluster.clone(), setup.staging.clone(), settings)
            .unwrap()
            .with_journal(Arc::new(crate::kube::PgJournal(pool.clone())), 1800),
    );
    let mut app = crate::testing::app(pool, root, k.clone(), Some(k), "M=1");
    app.config.worker_id = worker.into();
    Arc::new(app)
}

/// A run of a verify job as it was recorded: its state, how often it was taken up, and its
/// verification's result and reason.
type Recorded = (String, i32, Option<String>, Option<String>);

/// What a verify job's runs recorded, with paths and run ids as `ROOT` and `RUN`.
async fn recorded(pool: &sqlx::PgPool, setup: &Setup, job: Uuid) -> Vec<Recorded> {
    let rows: Vec<(Uuid, Recorded)> =
        sqlx::query_as::<_, (Uuid, String, i32, Option<String>, Option<String>)>(
            "select r.id, r.state, r.resumes, v.result, v.reason
         from runs r left join verifications v on v.id = r.verification_id
         where r.job_id = $1 order by r.started_at, r.id",
        )
        .bind(job)
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|(run, state, resumes, result, reason)| (run, (state, resumes, result, reason)))
        .collect();
    let root = setup._root.path().display().to_string();
    rows.into_iter()
        .map(|(run, (state, resumes, result, reason))| {
            let reason = reason.map(|r| r.replace(&root, "ROOT").replace(&run.to_string(), "RUN"));
            (state, resumes, result, reason)
        })
        .collect()
}

async fn job_state(pool: &sqlx::PgPool, job: Uuid) -> (String, i32, Option<Uuid>) {
    sqlx::query_as("select state, attempts, resume_run from jobs where id = $1")
        .bind(job)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// The verify path end to end, against a real Postgres. A worker runs a pair, and while the
/// cluster runs its first step the worker stops: it puts its job back (`app::release_held`, as on
/// SIGTERM) and exits. The run is suspended and its job queued with it, its attempt unused. The
/// next worker claims the job first, takes the run up, adopts the step Job that still runs, and
/// follows it. The run is recorded once, under its own id, with the verdict and the step Jobs a
/// fresh run of the pair has.
#[tokio::test]
async fn a_verify_job_whose_worker_stops_is_recorded_by_the_next_one() {
    let Some(fresh_pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let pool = crate::testing::pool().await.unwrap();
    let (kinds, classes) = (vec!["verify".to_string()], vec!["M".to_string()]);

    // A fresh run of the pair, for what the run taken up must equal.
    let plain = setup_simulated(ends_at_once);
    let fresh_app = app_on(&plain, &fresh_pool, "w");
    let (_, fresh_job) = crate::testing::pair(&fresh_pool, "pair").await;
    let job = jobs::claim(&fresh_pool, "w", &kinds, &classes, 60)
        .await
        .unwrap()
        .unwrap();
    crate::verify::run(&fresh_app, &job).await.unwrap();
    let fresh = recorded(&fresh_pool, &plain, fresh_job).await;
    assert_eq!(fresh.len(), 1, "{fresh:?}");
    assert_eq!(fresh[0].0, "finished", "{fresh:?}");
    let fresh_steps = step_jobs(&plain).len();
    assert!(fresh_steps > 0);

    // The first worker runs it, until the cluster runs its first step.
    let setup = setup_simulated(ends_at_once);
    setup.cluster.held.send_replace(vec![String::new()]);
    let first = app_on(&setup, &pool, "w");
    let (_, id) = crate::testing::pair(&pool, "pair").await;
    let job = jobs::claim(&pool, "w", &kinds, &classes, 60)
        .await
        .unwrap()
        .unwrap();
    let running_run = {
        let first = first.clone();
        tokio::spawn(async move { crate::verify::run(&first, &job).await })
    };
    running(&setup, 1).await;
    // It stops: its job goes back with its run suspended, and the process exits.
    assert_eq!(
        crate::app::release_held(&first, "stopped").await.unwrap(),
        1
    );
    running_run.abort();
    let _ = running_run.await;
    let (state, attempts, suspended) = job_state(&pool, id).await;
    assert_eq!((state.as_str(), attempts), ("queued", 0));
    let suspended = suspended.expect("the job takes its run up");
    assert_eq!(
        recorded(&pool, &setup, id).await,
        [("suspended".to_string(), 0, None, None)]
    );
    // Steps with no identity may have run before the step that was held: they run again.
    let made_before = step_jobs(&setup).len();
    assert!(made_before >= 1);
    // The next worker's pod starts with an empty work root.
    let _ = std::fs::remove_dir_all(
        setup
            .dir
            .parent()
            .unwrap()
            .join(format!("qed-run-{suspended}")),
    );

    // The next worker claims the job first and takes its run up with the step Job left.
    let next = app_on(&setup, &pool, "w2");
    let job = jobs::claim_within(&pool, "w2", &kinds, &classes, 60, Some(3))
        .await
        .unwrap()
        .unwrap();
    assert_eq!((job.id, job.resume_run), (id, Some(suspended)));
    setup.cluster.held.send_replace(vec![]);
    crate::verify::run(&next, &job).await.unwrap();

    let taken_up = recorded(&pool, &setup, id).await;
    assert_eq!(taken_up.len(), 1, "one run: {taken_up:?}");
    assert_eq!(
        (taken_up[0].0.as_str(), taken_up[0].1),
        ("finished", 1),
        "{taken_up:?}"
    );
    assert_eq!(
        (&taken_up[0].2, &taken_up[0].3),
        (&fresh[0].2, &fresh[0].3),
        "the verdict of a fresh run"
    );
    assert_eq!(
        step_jobs(&setup).len() - made_before,
        fresh_steps - 1,
        "the next worker made every step Job of a fresh run but the one it followed"
    );
    assert_eq!(
        (job_state(&pool, id).await.0, job_state(&pool, id).await.1),
        (
            job_state(&fresh_pool, fresh_job).await.0,
            job_state(&fresh_pool, fresh_job).await.1
        )
    );
    assert!(
        setup.cluster.kept.lock().unwrap().is_empty(),
        "no step Job is left"
    );
}
