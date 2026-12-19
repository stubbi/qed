//! A worker that takes up a run whose worker stopped (ADR 0053), on the fake cluster with
//! simulated steps: the step Jobs it keeps outlive the executor that made them, as pods outlive
//! their worker. A second executor on the same cluster, staging and journal is the next worker.

use std::sync::Arc;

use qed_verify::telemetry::AdoptedFrom;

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
    assert_eq!(next.adopt(&setup.dir, 1).await.unwrap(), Adopted::default());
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
    third.adopt(&setup.dir, 2).await.unwrap();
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
    next.adopt(&setup.dir, 1).await.unwrap();
    let (again, _) = run(&next, sh(&setup.dir, "true")).await;
    assert_eq!(adopted_from(&again), None, "another image");
    fresh_directory(&setup);
    let third = worker(&setup, &journal, |_| {});
    third.adopt(&setup.dir, 2).await.unwrap();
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
        next.adopt(&setup.dir, 1).await.unwrap();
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
    let adopted = next.adopt(&setup.dir, 1).await.unwrap();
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
    assert_eq!(next.adopt(&setup.dir, 1).await.unwrap().kept, 1);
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
    assert_eq!(next.adopt(&setup.dir, 1).await.unwrap().kept, 1);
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
    assert_eq!(next.adopt(&setup.dir, 1).await.unwrap().kept, 1);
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
    setup.exec.fence(&setup.dir, fence.clone());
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
    // A fence that was not renewed for three quarters of the lease does not hold either.
    assert!(!Fence::new(0).holds());
}
