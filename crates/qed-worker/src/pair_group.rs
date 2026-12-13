//! Verify jobs in pair groups (ADR 0046). A worker that claimed a verify job on its first attempt,
//! a private statement pair of one account's verification batch in an environment that groups,
//! claims up to `QED_PAIR_GROUP_SIZE - 1` more such jobs of the same account and environment and
//! verifies them as one group run: one volume, the members' commands in batches. Each member
//! keeps its own job, lease, run, attestation and log entry, recorded in a transaction of its own
//! exactly as a run alone is. A member that faults is queued again as a run alone would be; its
//! next attempt is not its first, so it runs alone with the environment's full limits. A member
//! that a batch sharing a sandbox gave no outcome of its own has its group run abandoned and runs
//! again alone at once, in a run and a work directory of its own.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use qed_core::db::jobs::{self, GroupKey};
use qed_core::db::{record, runs};
use qed_verify::group::{MemberRun, PairGroup, run_pair_group};
use qed_verify::pipeline::{Context, RunOutput};
use qed_verify::spec::{PairSpec, Spec};
use uuid::Uuid;

use crate::app::App;
use crate::modules::DbModules;
use crate::verify::{self, DbObserver, Prepared, WorkDir};

mod settings;
pub use settings::Settings;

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
            return Box::pin(verify::run_alone(app, lead)).await;
        }
    };
    let mut members = Vec::new();
    let mut alone = Vec::new();
    for job in std::iter::once(lead.clone()).chain(followers) {
        match verify::prepare(app, &job).await {
            Ok(Some(prepared)) => match group_pair(app, &prepared).await {
                Some(pair) => members.push(Member {
                    job,
                    prepared,
                    pair,
                }),
                None => alone.push((job, prepared)),
            },
            Ok(None) => {}
            Err(error) => fail(app, &job, None, &error).await,
        }
    }
    if members.len() < 2 {
        alone.extend(members.drain(..).map(|m| (m.job, m.prepared)));
    }
    let in_group = async {
        if members.is_empty() {
            return Vec::new();
        }
        tracing::info!(%group, members = members.len(), environment = %key.environment, "a pair group starts");
        Box::pin(run_members(app, group, &members)).await
    };
    // A job that cannot group runs beside the group, renewing its own lease, so that it does not
    // wait for the group with a lease nobody renews.
    let apart = futures::future::join_all(alone.iter().map(|(job, prepared)| async move {
        if let Err(error) = Box::pin(verify::run_created(app, job, prepared)).await {
            fail(app, job, Some(prepared.run_id), &error).await;
        }
    }));
    let (again, _) = futures::future::join(in_group, apart).await;
    futures::future::join_all(again.iter().map(|job| async move {
        if let Err(error) = Box::pin(verify::run_alone(app, job)).await {
            fail(app, job, None, &error).await;
        }
    }))
    .await;
    Ok(())
}

/// The member's pair when it may run in a group: a statement pair in an environment that groups,
/// whose inputs QED has given no verdict yet and which no canary, capture or trial selects.
async fn group_pair(app: &App, p: &Prepared<'_>) -> Option<PairSpec> {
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

/// Run the members as one group in one work directory, and record each. Returns the jobs whose
/// pairs must run again alone: a batch sharing a sandbox gave one of their commands no outcome of
/// their own, and their runs in the group are abandoned.
async fn run_members(app: &App, group: Uuid, members: &[Member<'_>]) -> Vec<jobs::Job> {
    let root = app.config.work_root.join(format!("qed-run-{group}"));
    let work = match WorkDir::create(root) {
        Ok(work) => work,
        Err(error) => {
            for m in members {
                fail(app, &m.job, Some(m.prepared.run_id), &error).await;
            }
            return Vec::new();
        }
    };
    let lost: Vec<Arc<AtomicBool>> = members.iter().map(|_| Arc::default()).collect();
    let hb = heartbeat(app, members, &lost);
    let s = &app.config.pair_groups;
    let executor = crate::room::Watched::new(app.executor.as_ref());
    let pair_group = PairGroup::new(&executor, members.len(), s.window, s.settle);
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
    let outs = run_pair_group(&pair_group, &pairs).await;
    hb.abort();
    app.executor.finish(work.path()).await;
    if let Some(refusal) = executor.refused() {
        for m in members {
            if let Err(error) =
                verify::wait_for_room(app, &m.job, m.prepared.run_id, &refusal).await
            {
                fail(app, &m.job, Some(m.prepared.run_id), &error).await;
            }
        }
        return Vec::new();
    }
    let mut again = Vec::new();
    for (k, (m, out)) in members.iter().zip(outs).enumerate() {
        let out = match out {
            _ if lost[k].load(Ordering::SeqCst) => Err(anyhow::anyhow!(
                "the job's lease was lost during the run; another worker has it"
            )),
            MemberRun::RunAlone(why) => {
                tracing::info!(job = %m.job.id, run = %m.prepared.run_id, %why, "a member runs again alone");
                crate::metrics::pair_group_reruns_alone();
                match runs::abandon(&app.pool, m.prepared.run_id).await {
                    Ok(()) => again.push(m.job.clone()),
                    Err(error) => fail(app, &m.job, Some(m.prepared.run_id), &error).await,
                }
                continue;
            }
            MemberRun::Ran(out) => *out,
        };
        let recorded = match out {
            Ok(out) => {
                record(
                    app,
                    m,
                    &out,
                    &contexts[k].work,
                    registries[k].as_ref(),
                    started,
                )
                .await
            }
            Err(error) => Err(error),
        };
        if let Err(error) = recorded {
            fail(app, &m.job, Some(m.prepared.run_id), &error).await;
        }
    }
    again
}

/// Record one member as a run alone is recorded, then its compiled modules (ADR 0023).
async fn record(
    app: &App,
    m: &Member<'_>,
    out: &RunOutput,
    work: &std::path::Path,
    registry: Option<&DbModules>,
    started: std::time::Instant,
) -> anyhow::Result<()> {
    let intent = record::RecordIntent::Ordinary;
    let (recorded, _) =
        verify::record_run(app, &m.job, &m.prepared, out, intent, None, started).await?;
    let att = &out.attestation;
    crate::modules::count_outcomes(att, registry, false);
    let n = verify::record_reusable(app, work, recorded.verification_id, att).await;
    if n > 0 {
        crate::metrics::modules_recorded("private", n);
    }
    Ok(())
}

/// Renew every member's lease while the group runs; a member whose lease is lost records nothing.
fn heartbeat(
    app: &App,
    members: &[Member<'_>],
    lost: &[Arc<AtomicBool>],
) -> tokio::task::JoinHandle<()> {
    let pool = app.pool.clone();
    let worker = app.config.worker_id.clone();
    let lease = app.config.lease_secs;
    let jobs: Vec<(Uuid, Arc<AtomicBool>)> = members
        .iter()
        .zip(lost)
        .map(|(m, l)| (m.job.id, l.clone()))
        .collect();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs((lease / 3).max(1) as u64)).await;
            for (id, lost) in &jobs {
                if lost.load(Ordering::SeqCst) {
                    continue;
                }
                match jobs::heartbeat(&pool, *id, &worker, lease).await {
                    Ok(true) => {}
                    Ok(false) => lost.store(true, Ordering::SeqCst),
                    Err(e) => {
                        tracing::warn!(job = %id, error = %e, "lease renewal failed; retrying")
                    }
                }
            }
        }
    })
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
