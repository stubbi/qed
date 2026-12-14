//! Verify jobs in pair groups (ADR 0046). A worker that claimed a verify job on its first attempt,
//! a private statement pair of one account's verification batch in an environment that groups,
//! claims up to `QED_PAIR_GROUP_SIZE - 1` more such jobs of the same account and environment and
//! verifies them as one group run: one volume, the members' commands in batches. Each member
//! keeps its own job, lease, run, attestation and log entry, recorded in a transaction of its own
//! exactly as a run alone is. A member that faults is queued again as a run alone would be; its
//! next attempt is not its first, so it runs alone with the environment's full limits.
//!
//! Every run alone counts as the run it is. The lead's own exclusions are checked before any
//! follower is claimed. A follower that cannot run in the group, and a member that a batch
//! sharing a sandbox gave no outcome of its own, go back to the queue without using an attempt and
//! never join a group again (`jobs::requeue_alone`); the normal claim then runs them alone. Such a
//! member goes back as soon as the group sends it alone, while the others go on. A member left
//! alone leaves its group before it runs. Each member's lease is renewed until its own record is
//! written, or until it is back in the queue.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use qed_core::db::jobs::{self, GroupKey};
use qed_core::db::{record, runs};
use qed_verify::group::{MemberRun, PairGroup, run_pair_group};
use qed_verify::pipeline::{Context, RunOutput};
use qed_verify::spec::{PairSpec, Spec};
use uuid::Uuid;

use crate::app::App;
use crate::modules::DbModules;
use crate::verify::{self, DbObserver, Inspected, Prepared, WorkDir};

mod settings;
pub use settings::Settings;

/// The bytes of members' logs from shared batches a worker holds at most, in its `/tmp`, until
/// each outcome is known to be the member's own (ADR 0046, decision 5). The bound depends on
/// stubbi/cloud `deploy/apps/qed/worker.yaml`, which gives the worker's `/tmp` an emptyDir with
/// `sizeLimit: 2Gi`; past it the kubelet evicts the pod and every run on it is lost. This leaves
/// half of it. Lower this before that emptyDir shrinks.
pub const HELD_LOGS_PER_WORKER: u64 = 1 << 30;
const _: () = assert!(
    HELD_LOGS_PER_WORKER < 2 << 30,
    "below the worker's 2 GiB /tmp"
);

/// One group run's share of [`HELD_LOGS_PER_WORKER`], for a worker with these slots per cost
/// class (`QED_CLASSES`). A worker runs at most one group run per slot, so the shares never add up
/// to more, and one group's logs never make a member of another group run alone. `PairGroup`
/// splits the share equally among the members.
pub fn held_log_share(classes: &std::collections::BTreeMap<String, usize>) -> u64 {
    let slots: usize = classes.values().sum();
    HELD_LOGS_PER_WORKER / slots.max(1) as u64
}

/// The jobs this worker holds that a pair group sent to run alone and that are not back in the
/// queue yet. A member is noted the moment its group sends it alone, before anything is awaited,
/// so that a worker that stops puts it back with its mark (`jobs::release_held`) even when the
/// stop cut its put-back short.
#[derive(Default)]
pub struct SentAlone(Mutex<HashSet<Uuid>>);

impl SentAlone {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashSet<Uuid>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn note(&self, job: Uuid) {
        self.lock().insert(job);
    }

    fn forget(&self, job: Uuid) {
        self.lock().remove(&job);
    }

    /// The jobs noted and not yet back in the queue.
    pub fn held(&self) -> Vec<Uuid> {
        self.lock().iter().copied().collect()
    }
}

/// The group key of `job`, when it may lead a group. Any doubt runs it alone. A job of an
/// environment whose library replay is pending (ADR 0048) leads none: it runs alone, which holds
/// it until the replay ends, and no follower is claimed only to be held.
pub async fn lead(app: &App, job: &jobs::Job) -> Option<GroupKey> {
    let s = &app.config.pair_groups;
    if s.size <= 1 || job.kind != "verify" || job.attempts != 1 {
        return None;
    }
    match jobs::group_key(&app.pool, &app.config.worker_id, job).await {
        Ok(Some(key)) if s.groups(&key.environment) && !replay_holds(app, &key.environment) => {
            Some(key)
        }
        Ok(_) => None,
        Err(error) => {
            tracing::warn!(job = %job.id, %error, "could not tell whether the job may lead a group; it runs alone");
            None
        }
    }
}

/// Whether verify jobs of `environment` wait for its library replay (ADR 0048).
fn replay_holds(app: &App, environment: &str) -> bool {
    let Some(rt) = &app.library_replay else {
        return false;
    };
    app.environments
        .by_id
        .get(environment)
        .is_some_and(|(env, _, _)| rt.holds(env))
}

/// A member ready to run in the group, or one that must run alone.
struct Member<'a> {
    job: jobs::Job,
    prepared: Prepared<'a>,
    pair: PairSpec,
}

/// Verify `lead` with the followers it can claim, as one group run.
pub async fn run(app: &App, lead: &jobs::Job, key: GroupKey) -> anyhow::Result<()> {
    // Whether the lead may group is known before any follower is claimed.
    let Some(inspected) = verify::inspect(app, lead).await? else {
        return Ok(());
    };
    let pair = group_pair(app, &inspected).await;
    let Some(prepared) = verify::create(app, lead, inspected).await? else {
        return Ok(());
    };
    let Some(pair) = pair else {
        return alone(app, lead, &prepared).await;
    };
    let group = Uuid::new_v4();
    let s = &app.config.pair_groups;
    let followers = match jobs::claim_group(
        &app.pool,
        &app.config.worker_id,
        lead.id,
        &key,
        group,
        s.size as i64 - 1,
        app.config.lease_secs,
    )
    .await
    {
        Ok(followers) => followers,
        Err(error) => {
            tracing::warn!(job = %lead.id, %error, "could not claim a group; the job runs alone");
            return leave_and_run_alone(app, lead, &prepared).await;
        }
    };
    let mut members = vec![Member {
        job: lead.clone(),
        prepared,
        pair,
    }];
    for job in followers {
        if let Some(member) = follower(app, job, group).await {
            members.push(member);
        }
    }
    if members.len() < 2 {
        let Member { job, prepared, .. } = members.remove(0);
        return leave_and_run_alone(app, &job, &prepared).await;
    }
    tracing::info!(%group, members = members.len(), environment = %key.environment, "a pair group starts");
    crate::metrics::pair_group_members(members.len() as u64);
    Box::pin(run_members(app, group, &members)).await;
    Ok(())
}

/// A claimed follower ready to run in the group. One that cannot run in it goes back to the
/// queue to run alone; one that ended or waits for its library replay is left as `inspect` left
/// it.
async fn follower(app: &App, job: jobs::Job, group: Uuid) -> Option<Member<'_>> {
    let inspected = match verify::inspect(app, &job).await {
        Ok(Some(inspected)) => inspected,
        Ok(None) => return None,
        Err(error) => {
            fail(app, &job, None, &error).await;
            return None;
        }
    };
    let Some(pair) = group_pair(app, &inspected).await else {
        put_back(app, &job, group, "it cannot run in a pair group").await;
        return None;
    };
    match verify::create(app, &job, inspected).await {
        Ok(Some(prepared)) => Some(Member {
            job,
            prepared,
            pair,
        }),
        Ok(None) => None,
        Err(error) => {
            fail(app, &job, None, &error).await;
            None
        }
    }
}

/// Run a prepared job alone, as `verify::run_alone` does.
async fn alone(app: &App, job: &jobs::Job, p: &Prepared<'_>) -> anyhow::Result<()> {
    let r = Box::pin(verify::run_created(app, job, p)).await;
    if r.is_err() {
        runs::abandon(&app.pool, p.run_id).await?;
    }
    r
}

/// A member left without a group leaves it, so that it counts as the run it is, and runs alone.
async fn leave_and_run_alone(app: &App, job: &jobs::Job, p: &Prepared<'_>) -> anyhow::Result<()> {
    if !jobs::leave_group(&app.pool, job.id, &app.config.worker_id).await? {
        runs::abandon(&app.pool, p.run_id).await?;
        anyhow::bail!("the job's lease was lost before it ran; another worker has it");
    }
    alone(app, job, p).await
}

/// Put a member of `group` back in the queue to run alone, without using its attempt. Returns
/// whether it went back (`false`: it is no longer held in the group, maybe by another worker or by
/// a run alone that followed a put-back whose reply was lost), or `None` when the write failed.
async fn put_back(app: &App, job: &jobs::Job, group: Uuid, why: &str) -> Option<bool> {
    match jobs::requeue_alone(&app.pool, job.id, &app.config.worker_id, group).await {
        Ok(true) => {
            tracing::info!(job = %job.id, why, "a member of a pair group goes back to the queue to run alone");
            Some(true)
        }
        Ok(false) => {
            tracing::warn!(job = %job.id, why, "a member to put back was no longer held");
            Some(false)
        }
        Err(error) => {
            tracing::error!(job = %job.id, %error, "putting a member back failed");
            None
        }
    }
}

/// Put back a member that a shared batch sent to run alone, and stop renewing its lease. Returns
/// whether this worker is done with the job: it went back, or it is no longer held in the group.
/// After a failed write the job stays noted in [`SentAlone`] and its lease is still renewed.
async fn send_back(
    app: &App,
    group: Uuid,
    k: usize,
    job: &jobs::Job,
    why: &str,
    leases: &Leases,
) -> bool {
    let Some(back) = put_back(app, job, group, why).await else {
        return false;
    };
    if back {
        crate::metrics::pair_group_reruns_alone();
    }
    leases.done(k);
    app.sent_alone.forget(job.id);
    true
}

/// Why a member goes back when its put-back failed while its group ran.
const SENT_ALONE: &str = "a batch sharing a sandbox gave it no outcome of its own";

/// Hears from the group which members a shared batch sent to run alone, and puts each back in the
/// queue at once, while the other members go on (ADR 0046, decision 5). A refusal for room says
/// nothing about the member: such a member waits for room with the others when the group run
/// ends, as every member of a refused run does.
struct SendBack<'a> {
    jobs: Vec<Uuid>,
    noted: &'a SentAlone,
    state: Mutex<Sending>,
    woken: tokio::sync::Notify,
}

struct Sending {
    /// Members sent alone for a cause of their own or of the batch, never only the room.
    alone: Vec<bool>,
    /// Those not yet put back, with why.
    waiting: Vec<(usize, String)>,
}

impl<'a> SendBack<'a> {
    fn new(jobs: Vec<Uuid>, noted: &'a SentAlone) -> SendBack<'a> {
        SendBack {
            state: Mutex::new(Sending {
                alone: vec![false; jobs.len()],
                waiting: vec![],
            }),
            jobs,
            noted,
            woken: tokio::sync::Notify::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Sending> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Which members the group sent alone for a cause other than the room.
    fn alone(&self) -> Vec<bool> {
        self.lock().alone.clone()
    }

    /// Put back each member as soon as the group sends it alone, until `ended` is set and what
    /// it sent before is handled. Returns which members this worker is done with.
    async fn put_back_each(
        &self,
        app: &App,
        group: Uuid,
        members: &[Member<'_>],
        leases: &Leases,
        ended: &AtomicBool,
    ) -> Vec<bool> {
        let mut done = vec![false; members.len()];
        loop {
            let last = ended.load(Ordering::SeqCst);
            let waiting = std::mem::take(&mut self.lock().waiting);
            for (k, why) in waiting {
                done[k] = send_back(app, group, k, &members[k].job, &why, leases).await;
            }
            if last {
                return done;
            }
            self.woken.notified().await;
        }
    }

    /// The group run has ended: the last round of `put_back_each` follows.
    fn end(&self, ended: &AtomicBool) {
        ended.store(true, Ordering::SeqCst);
        self.woken.notify_one();
    }
}

impl qed_verify::group::SentAlone for SendBack<'_> {
    fn sent_alone(&self, position: usize, why: &str, error: Option<&anyhow::Error>) {
        if error.is_some_and(|e| crate::room::no_room(e).is_some()) {
            return;
        }
        let Some(&job) = self.jobs.get(position) else {
            return;
        };
        {
            let mut s = self.lock();
            if s.alone[position] {
                return;
            }
            s.alone[position] = true;
            self.noted.note(job);
            s.waiting.push((position, why.to_string()));
        }
        self.woken.notify_one();
    }
}

/// The member's pair when it may run in a group: a statement pair in an environment that groups,
/// whose inputs QED has given no verdict yet and which no canary, capture or trial selects.
async fn group_pair(app: &App, p: &Inspected<'_>) -> Option<PairSpec> {
    let Spec::Pair(pair) = &p.spec else {
        return None;
    };
    let c = &app.config;
    if pair.style != qed_verify::spec::PairStyle::Statement
        || !c.pair_groups.groups(&p.env.id)
        || c.allows_fast_terminal_poll_canary(p.env, &p.spec)
        || c.allows_early_reader_seed_canary(p.env, &p.spec)
        || c.first_placement_spread.allows(p.env, &p.spec)
        || c.allows_replay_memory_canary(p.env, &p.spec)
        || c.allows_stage_codec_canary(p.env, &p.spec)
        || c.allows_comparator_derive_canary(p.env, &p.spec)
        || c.allows_warm_placement_canary(p.env, &p.spec)
        || c.allows_pair_readers_prestage_canary(p.env, &p.spec)
        || crate::dependency_base_capture::selects(c, p.env, &p.spec, p.input)
    {
        return None;
    }
    // A run of inputs that already have a verdict re-checks QED's build of them (ADR 0023).
    match qed_core::db::registry::has_verdict(&app.pool, p.input).await {
        Ok(false) => Some(pair.clone()),
        _ => None,
    }
}

/// Run the members as one group in one work directory, and record each. A member that a batch
/// sharing a sandbox gave no outcome of its own goes back to the queue to run alone.
async fn run_members(app: &App, group: Uuid, members: &[Member<'_>]) {
    let root = app.config.work_root.join(format!("qed-run-{group}"));
    let work = match WorkDir::create(root) {
        Ok(work) => work,
        Err(error) => {
            for m in members {
                fail(app, &m.job, Some(m.prepared.run_id), &error).await;
            }
            return;
        }
    };
    let leases = Leases::renew(app, members);
    let s = &app.config.pair_groups;
    let executor = crate::room::Watched::new(app.executor.as_ref());
    let sending = SendBack::new(members.iter().map(|m| m.job.id).collect(), &app.sent_alone);
    let pair_group = PairGroup::new(
        &executor,
        members.len(),
        s.window,
        s.settle,
        held_log_share(&app.config.classes),
    )
    .telling(&sending);
    let handles: Vec<_> = (0..members.len()).map(|k| pair_group.member(k)).collect();
    let observers: Vec<_> = members
        .iter()
        .map(|m| DbObserver::new(app.pool.clone(), m.prepared.run_id))
        .collect();
    let mut registries = Vec::with_capacity(members.len());
    for m in members {
        registries.push(
            DbModules::for_candidate(&app.pool, m.prepared.input.id)
                .await
                .ok(),
        );
    }
    // Each member names the replay set of its library image, as a run alone does (ADR 0048).
    // `verify::prepare` held every member whose environment's replay is pending.
    let mut replay_sets = Vec::with_capacity(members.len());
    for m in members {
        replay_sets.push(crate::library_replay::named_set(app, m.prepared.env).await);
    }
    let mut contexts = Vec::with_capacity(members.len());
    for (k, m) in members.iter().enumerate() {
        let dir = work.path().join(format!("m{k}"));
        if let Err(error) = std::fs::create_dir_all(&dir).and_then(|()| {
            std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        }) {
            tracing::warn!(%group, %error, "a member's work directory could not be made");
        }
        contexts.push(Context {
            env: m.prepared.env,
            reference: m.prepared.reference,
            reference_sha256: m.prepared.reference_sha256.to_string(),
            executor: &handles[k],
            blobs: app.blobs.as_ref(),
            observer: &observers[k],
            work: dir,
            run_id: m.prepared.run_id.to_string(),
            runner: "qed".into(),
            operated_by: "qed".into(),
            keep_exports_up_to: app.config.keep_exports_up_to,
            limits: Default::default(),
            allow_shared_module_replay: app
                .config
                .shared_module_replay
                .allows(m.prepared.env, &m.prepared.spec),
            replay_memory_canary: false,
            stage_codec_canary: false,
            comparator_derive_canary: false,
            warm_placement_canary: false,
            pair_readers_prestage_canary: false,
            library_replay: replay_sets[k].clone(),
            modules: registries[k]
                .as_ref()
                .map(|r| r as &dyn qed_verify::reuse::ModuleRegistry),
        });
    }
    let started = std::time::Instant::now();
    let pairs: Vec<(&Context<'_>, &PairSpec)> = contexts
        .iter()
        .zip(members)
        .map(|(c, m)| (c, &m.pair))
        .collect();
    let ended = AtomicBool::new(false);
    let (outs, sent_back) = tokio::join!(
        async {
            let outs = run_pair_group(&pair_group, &pairs).await;
            sending.end(&ended);
            outs
        },
        sending.put_back_each(app, group, members, &leases, &ended),
    );
    app.executor.finish(work.path()).await;
    // A member already back in the queue may be running alone by now, even on this worker: nothing
    // here touches its job again. One whose put-back failed goes back now, still marked, whatever
    // else its run met; the put-back matches only the job's claim in this group, so it never takes
    // a run alone that followed a first write whose reply was lost.
    let alone = sending.alone();
    if let Some(refusal) = executor.refused() {
        for (k, m) in members.iter().enumerate() {
            if sent_back[k] {
                continue;
            }
            if alone[k] {
                send_back(app, group, k, &m.job, SENT_ALONE, &leases).await;
            } else if let Err(error) =
                verify::wait_for_room(app, &m.job, m.prepared.run_id, &refusal).await
            {
                fail(app, &m.job, Some(m.prepared.run_id), &error).await;
            }
            leases.done(k);
        }
        return;
    }
    // Every member's verdict is recorded before any member's compiled modules, and each lease is
    // renewed until its member's own record is written.
    let mut recorded = Vec::with_capacity(members.len());
    for (k, (m, out)) in members.iter().zip(outs).enumerate() {
        if sent_back[k] {
            continue;
        }
        // Keep this before the lease check. After a first put-back that committed but lost its
        // reply, the lease reads as lost, and that arm calls `fail`, which matches only the job,
        // the worker and `running`: it could fail a run alone of the same job on this worker.
        if alone[k] {
            send_back(app, group, k, &m.job, SENT_ALONE, &leases).await;
            leases.done(k);
            continue;
        }
        let out = match out {
            _ if leases.lost(k) => Err(anyhow::anyhow!(
                "the job's lease was lost during the run; another worker has it"
            )),
            MemberRun::RunAlone(why) => {
                send_back(app, group, k, &m.job, &why, &leases).await;
                leases.done(k);
                continue;
            }
            MemberRun::Ran(out) => *out,
        };
        let intent = record::RecordIntent::Ordinary;
        let written = match out {
            Ok(out) => verify::record_run(app, &m.job, &m.prepared, &out, intent, None, started)
                .await
                .map(|(r, _)| (r.verification_id, out)),
            Err(error) => Err(error),
        };
        leases.done(k);
        match written {
            Ok((verification, out)) => recorded.push((k, verification, out)),
            Err(error) => fail(app, &m.job, Some(m.prepared.run_id), &error).await,
        }
    }
    drop(leases);
    for (k, verification, out) in recorded {
        record_modules(
            app,
            &contexts[k].work,
            registries[k].as_ref(),
            verification,
            &out,
        )
        .await;
    }
}

/// Record a member's compiled modules after its verdict, as a run alone does (ADR 0023).
async fn record_modules(
    app: &App,
    work: &std::path::Path,
    registry: Option<&DbModules>,
    verification: Uuid,
    out: &RunOutput,
) {
    let att = &out.attestation;
    crate::modules::count_outcomes(att, registry, false);
    let n = verify::record_reusable(app, work, verification, att).await;
    if n > 0 {
        crate::metrics::modules_recorded("private", n);
    }
}

/// The leases of a group's members, renewed until each member's own record is written. A member
/// whose lease is lost records nothing. Dropping it stops the renewal.
struct Leases {
    renewing: Arc<Mutex<Vec<Option<Uuid>>>>,
    lost: Vec<Arc<AtomicBool>>,
    task: tokio::task::JoinHandle<()>,
}

impl Leases {
    fn renew(app: &App, members: &[Member<'_>]) -> Leases {
        let renewing = Arc::new(Mutex::new(
            members.iter().map(|m| Some(m.job.id)).collect::<Vec<_>>(),
        ));
        let lost: Vec<Arc<AtomicBool>> = members.iter().map(|_| Arc::default()).collect();
        let pool = app.pool.clone();
        let worker = app.config.worker_id.clone();
        let lease = app.config.lease_secs;
        let task = {
            let renewing = renewing.clone();
            let lost = lost.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs((lease / 3).max(1) as u64))
                        .await;
                    let ids: Vec<Option<Uuid>> =
                        renewing.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    for (k, id) in ids.into_iter().enumerate() {
                        let Some(id) = id else { continue };
                        if lost[k].load(Ordering::SeqCst) {
                            continue;
                        }
                        match jobs::heartbeat(&pool, id, &worker, lease).await {
                            Ok(true) => {}
                            Ok(false) => lost[k].store(true, Ordering::SeqCst),
                            Err(e) => {
                                tracing::warn!(job = %id, error = %e, "lease renewal failed; retrying")
                            }
                        }
                    }
                }
            })
        };
        Leases {
            renewing,
            lost,
            task,
        }
    }

    fn lost(&self, k: usize) -> bool {
        self.lost[k].load(Ordering::SeqCst)
    }

    /// Member `k`'s record is written, or its job went back: its lease is no longer renewed.
    fn done(&self, k: usize) {
        if let Some(slot) = self
            .renewing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(k)
        {
            *slot = None;
        }
    }
}

impl Drop for Leases {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// What a run alone's failure leaves: its run abandoned and its job's attempt failed.
async fn fail(app: &App, job: &jobs::Job, run: Option<Uuid>, error: &anyhow::Error) {
    let error = format!("{error:#}");
    tracing::warn!(job = %job.id, %error, "a member of a pair group failed");
    if let Some(run) = run
        && let Err(e) = runs::abandon(&app.pool, run).await
    {
        tracing::error!(error = %e, "abandoning a member's run failed");
    }
    if let Err(e) = jobs::fail(&app.pool, job.id, &app.config.worker_id, &error).await {
        tracing::error!(error = %e, "recording a member's failure failed");
    }
}

#[cfg(test)]
mod tests;
