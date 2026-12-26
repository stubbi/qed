//! The worker's side of the cache for identical inputs (ADR 0055 decision 7; ADR 0025 decision 3;
//! docs/verification.md, "Identical inputs").
//!
//! The worker says what it verifies with: for each route it serves, the prefix of the key, the
//! SHA-256 of everything a verdict depends on besides the input ([`prefix`]). It publishes them
//! before it takes its first job ([`publish_first`]), then every 15 seconds ([`publish_loop`]),
//! and removes them when it stops. When it records a pass or a fail of
//! an ordinary run of a source or a pair, it writes the verdict under the key the run's own facts
//! give, in the same transaction. The worker never answers from the cache: sweeps, rechecks and
//! every job it claims run.
//!
//! What the prefix binds, and why nothing else decides a verdict:
//!
//! - **The verifier.** The SHA-256 of this process's binary, which runs the pipeline, decides
//!   each step's verdict, analyses the exports and seals the attestation (the attestation's
//!   `verifier_sha256`; the worker image embeds its commit, so every release is a new key); the
//!   version; the verify image by digest (`QED_VERIFY_IMAGE`, also in each environment's
//!   `images.verify`); the executor and sandbox; and every setting of the worker and of its
//!   Kubernetes Jobs that can change what a run does, from step limits to each canary's
//!   selector ([`settings`]). Both settings lists destructure their structs field by field, so a
//!   new field does not compile until it is placed in the key or shown not to decide a verdict.
//!   The versions of the policies that may refuse inputs (`qed_core::refusal`); a refusal is a
//!   fault, so it is never cached, and a new policy is a new key.
//! - **The environment.** Its whole descriptor ([`environment`]): the toolchain, the packages,
//!   the images by digest, the kernel profile, each kernel with its arguments, version, counted
//!   or advisory policy and axiom policy (`standard_axioms_only`), the comparator, the step
//!   limit; the SHA-256 of every tool binary the worker can read, as the attestation records
//!   them; the reference table's digest (`evidence.reference_sha256`); the library image's
//!   digest and basis (ADR 0058), plus any sealed library replay set a
//!   run names (ADR 0048).
//! - **The request.** A source, a course draft (which also records the module graph and closure
//!   hashes the course's rules compare), or a pair.
//!
//! Execution strategies the settings choose (module reuse, shared replay, pair groups, prestaged
//! readers, placement) are deterministic in the settings and the input, and each is qualified by
//! its ADR to give the verdict a plain run gives. Private base captures and dependency trials
//! record no row. ADR 0052's defect records are not built: a defect is fixed by a new kernel or
//! verifier binary, and a new binary is a new key.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use qed_core::attestation::Attestation;
use qed_core::db::input_cache::{self as cache, Request};
use qed_core::library_replay::LibraryReplayRef;
use qed_verify::env::Environment;
use qed_verify::spec::Spec;
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};

use crate::app::App;
use crate::config::Config;
use crate::kube::JobSettings;

/// SHA-256 of a file the worker reads, once per process: the binaries do not change while it
/// runs. `missing` when it cannot be read, as the attestation's tools record it.
fn file_sha256(path: &Path) -> String {
    static SEEN: LazyLock<Mutex<HashMap<PathBuf, String>>> = LazyLock::new(Default::default);
    if let Some(h) = SEEN.lock().unwrap_or_else(|e| e.into_inner()).get(path) {
        return h.clone();
    }
    let h = qed_verify::pipeline::file_sha256(path).unwrap_or_else(|_| "missing".into());
    SEEN.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(path.to_path_buf(), h.clone());
    h
}

/// SHA-256 of this process's binary: the attestation's `verifier_sha256`.
pub fn binary_sha256() -> String {
    std::env::current_exe()
        .map(|p| file_sha256(&p))
        .unwrap_or_else(|_| "missing".into())
}

/// Every setting of the worker and of its Kubernetes Jobs that can change what a run does. A
/// field left out is named with the reason it cannot change a verdict.
pub fn settings(config: &Config, kube: Option<&JobSettings>) -> String {
    let Config {
        // Connections, identity, schedules and housekeeping: where and when, not what, a run
        // checks.
        database_url: _,
        worker_id: _,
        environments_dir: _,
        projects: _,
        sweep_sample_secs: _,
        sweep_sample_size: _,
        blobs: _,
        log_key: _,
        rekor: _,
        work_root: _,
        classes: _,
        elastic_classes: _,
        lease_secs: _,
        shutdown_grace_secs: _,
        // When a stopped worker's run may be taken up. An adopted step is used only when its Job
        // is the one this worker would make (`kube::adopt`), so it decides nothing here.
        adopt_secs: _,
        room_wait_secs: _,
        head_interval_secs: _,
        fast_signing_cadence: _,
        http_addr: _,
        metrics_addr: _,
        module_cache_secs: _,
        pisa_url: _,
        namespace: _,
        // How many pair analyses run at once: when a run's analysis starts, not what it decides.
        analyses_at_once: _,
        // The lane holds runs for checks (scheduling); the memory a step of a small source run
        // requests can end it in a fault, so it is in the key, as the Jobs' step memory is.
        interactive:
            crate::lane::Settings {
                reserved: _,
                step_memory: small_step_memory,
            },
        // Where a pair's exports are parsed, and the memory a child may use: a child that runs
        // out of it ends the run in a fault.
        analysis_in_child,
        analysis_memory_bytes,
        // The environments themselves are in `environment`.
        registry_policy,
        environment_images,
        shared_module_replay,
        pair_groups,
        slots: _,
        max_runs: _,
        replay_memory_canary,
        stage_codec_canary,
        comparator_derive_canary,
        warm_placement_canary,
        first_placement_spread,
        pair_readers_prestage_canary,
        fast_terminal_poll_canary,
        early_reader_seed_canary,
        dependency_base_capture,
        dependency_trial,
        default_environment,
        keep_exports_up_to,
        executor,
        sandbox,
        verify_image,
        runtime_class,
    } = config;
    let jobs = kube.map(|k| {
        let JobSettings {
            // Where the Jobs run and how they are cleaned up.
            namespace: _,
            pool: _,
            priority_class: _,
            work_root: _,
            volume_size: _,
            storage_class: _,
            ttl_after_finished: _,
            pull_secret: _,
            chunk_bytes: _,
            image,
            environment_images,
            runtime_class,
            step_memory,
            step_memory_min,
            step_cpu,
            run_steps,
            run_memory,
            collect_timeout,
            max_output_bytes,
            stage_codec,
            stage_codec_canary,
            warm_library,
            batch_step,
        } = k;
        format!(
            "{image:?}|{environment_images:?}|{runtime_class:?}|{step_memory:?}|\
             {step_memory_min:?}|{step_cpu:?}|{run_steps:?}|{run_memory:?}|{collect_timeout:?}|\
             {max_output_bytes:?}|{stage_codec:?}|{stage_codec_canary:?}|{warm_library:?}|\
             {batch_step:?}"
        )
    });
    // The two private selectors print no pins; whether they are set is enough here: a run they
    // select records no row.
    let text = format!(
        "{registry_policy:?}|{environment_images:?}|{shared_module_replay:?}|{pair_groups:?}|\
         {replay_memory_canary:?}|{stage_codec_canary:?}|\
         {comparator_derive_canary:?}|{warm_placement_canary:?}|{first_placement_spread:?}|\
         {pair_readers_prestage_canary:?}|{fast_terminal_poll_canary:?}|\
         {early_reader_seed_canary:?}|{}|{}|{default_environment:?}|{keep_exports_up_to:?}|\
         {executor:?}|{sandbox:?}|{verify_image:?}|{runtime_class:?}|{jobs:?}|\
         {small_step_memory:?}|{analysis_in_child:?}|{analysis_memory_bytes:?}",
        dependency_base_capture.is_some(),
        dependency_trial.is_some(),
    );
    qed_core::sha256_hex(text.as_bytes())
}

/// The verifier this worker runs.
pub fn verifier(app: &App) -> Value {
    json!({
        "version": format!("qed-verify {}", qed_verify::pipeline::VERSION),
        "binary_sha256": binary_sha256(),
        "verify_image": app.config.verify_image,
        "settings_sha256": settings(&app.config, app.kube.as_ref().map(|k| &k.settings)),
        // The policies that may refuse inputs, with their versions. Their code ships in this
        // binary, which the key names too; a refusal is a fault and is never cached.
        "refusal_policies": [qed_core::refusal::INPUT_POLICY, qed_core::refusal::CAPTURE_POLICY],
    })
}

/// The tools a run in `env` records with their digests, as the attestation's environment does.
fn tools(env: &Environment) -> Vec<(String, String)> {
    let mut paths = vec![
        ("lean".to_string(), env.lean()),
        ("qed-export".to_string(), env.exporter.clone()),
    ];
    if let Some(m) = &env.module_check {
        paths.push(("qed-modcheck".into(), m.clone()));
    }
    for k in &env.kernels {
        if let Some(b) = k.argv.first() {
            paths.push((k.name.clone(), PathBuf::from(b)));
        }
    }
    if let Some(c) = &env.comparator {
        paths.push(("lake comparator".into(), c.lake.clone()));
    }
    paths
        .into_iter()
        .map(|(name, path)| (name, file_sha256(&path)))
        .collect()
}

/// What a verdict in `env` depends on: the whole descriptor, every field by name.
pub fn environment(
    _app: &App,
    env: &Environment,
    reference_sha256: &str,
    replay: Option<&LibraryReplayRef>,
) -> anyhow::Result<Value> {
    let library = qed_core::library_basis::LibraryRecord::of(
        &env.id,
        env.images.get("environment").map(String::as_str),
    );
    Ok(json!({
        "descriptor_sha256": qed_core::canonical::sha256_of_serializable(env)?,
        "tools": tools(env),
        "reference_sha256": reference_sha256,
        "library": library,
        "library_replay": replay,
    }))
}

/// The prefix of a key for `request` in `env` on this worker.
pub fn prefix(
    app: &App,
    env: &Environment,
    reference_sha256: &str,
    replay: Option<&LibraryReplayRef>,
    request: Request,
) -> anyhow::Result<String> {
    Ok(cache::prefix(
        &verifier(app),
        &environment(app, env, reference_sha256, replay)?,
        request,
    )?)
}

/// The prefixes of the routes this worker serves now. A source route follows the environment a
/// native draft of the toolchain would get.
pub async fn routes(app: &App) -> anyhow::Result<BTreeMap<String, String>> {
    let mut routes = BTreeMap::new();
    let toolchains: BTreeSet<&str> = app
        .environments
        .by_id
        .values()
        .map(|(env, _, _)| env.toolchain.as_str())
        .collect();
    for toolchain in toolchains {
        let Some((env, _, reference_sha256)) = app.environments.choose(
            &json!({}),
            Some(toolchain),
            app.config.default_environment.as_deref(),
        ) else {
            continue;
        };

        for course in [false, true] {
            let p = prefix(app, env, reference_sha256, None, Request::Source { course })?;
            routes.insert(cache::source_route(toolchain, course), p);
        }
    }
    for (env, _, reference_sha256) in app.environments.by_id.values() {
        let p = prefix(app, env, reference_sha256, None, Request::Pair)?;
        routes.insert(cache::pair_route(&env.id), p);
    }
    Ok(routes)
}

/// How often a worker publishes its routes: four times within `cache::LIVE_SECS`.
pub const PUBLISH_EVERY: Duration = Duration::from_secs(15);

/// Publish the routes this worker serves.
pub async fn publish(app: &App) -> anyhow::Result<()> {
    // Start the local deadline before the database clock records the heartbeat.
    // Leave one publish interval of margin for a claim already in flight.
    let deadline =
        std::time::Instant::now() + Duration::from_secs(cache::LIVE_SECS as u64) - PUBLISH_EVERY;
    let mut routes = routes(app).await?;
    let denied = app.kube.as_ref().is_some_and(|k| k.verifier_paused());
    if app.kube.as_ref().is_some_and(|k| k.verifier_denied()) {
        routes.clear();
    } else if app.kube.is_some() {
        routes.insert("@verify".to_owned(), app.config.verify_image.clone());
        if let Some(tag) = qed_core::build::BuildInfo::current().tag {
            routes.insert("@worker".to_owned(), tag.to_owned());
        }
    }
    cache::publish_routes(&app.pool, &app.config.worker_id, &binary_sha256(), &routes).await?;
    if let Some(lease) = &app.route_lease {
        *lease.lock().unwrap_or_else(|e| e.into_inner()) = (!denied).then_some(deadline);
    }
    Ok(())
}

/// Publish before the worker takes its first job, trying again until it succeeds: the site
/// answers a draft only while every worker that may run it names the same verifier, so a worker
/// it does not know of must not run anything.
pub async fn publish_first(app: &App) {
    loop {
        match tokio::time::timeout(PUBLISH_EVERY, publish(app)).await {
            Ok(Ok(())) => return,
            Ok(Err(e)) => {
                tracing::warn!(error = %format!("{e:#}"), "publishing the cache routes failed; trying again")
            }
            Err(_) => tracing::warn!("publishing the cache routes took too long; trying again"),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// Publish every [`PUBLISH_EVERY`] until `stop`, in a loop of its own: a housekeeping pass may take
/// minutes, and the worker must not drop out of the live set while it takes jobs.
pub async fn publish_loop(app: Arc<App>, mut stop: tokio::sync::watch::Receiver<bool>) {
    let mut every = tokio::time::interval(PUBLISH_EVERY);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = every.tick() => {}
            _ = stop.changed() => {}
        }
        if *stop.borrow() {
            return;
        }
        match tokio::time::timeout(PUBLISH_EVERY, publish(&app)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                tracing::warn!(error = %format!("{e:#}"), "publishing the cache routes failed")
            }
            Err(_) => tracing::warn!("publishing the cache routes took too long"),
        }
    }
}

/// The worker stops: it serves no route.
pub async fn forget(app: &App) {
    if let Err(error) = cache::forget_worker(&app.pool, &app.config.worker_id).await {
        tracing::warn!(%error, "could not remove this worker's routes; they expire");
    }
}

/// The key of a finished run, from its own facts, or `None` when its verdict may not answer
/// another input: not a source or a pair, or an attestation that is not sealed or does not
/// describe the run as this worker would.
pub fn run_key(
    app: &App,
    spec: &Spec,
    env: &Environment,
    reference_sha256: &str,
    course: bool,
    att: &Attestation,
) -> anyhow::Result<Option<String>> {
    let (request, input) = match spec {
        Spec::Source(s) => (
            Request::Source { course },
            cache::source_input(s.revision.id())?,
        ),
        Spec::Pair(p) => (Request::Pair, cache::pair_input(&p.replay_input_sha256()?)?),
        Spec::Project(_) => return Ok(None),
    };
    let e = &att.environment;
    if !att.check_seal()
        || e.library
            != qed_core::library_basis::LibraryRecord::of(
                &env.id,
                env.images.get("environment").map(String::as_str),
            )
        || e.id != env.id
        || e.kernel_profile != env.kernel_profile
        || e.images != env.images
        || e.verifier_sha256 != binary_sha256()
        || att.evidence.reference_sha256 != reference_sha256
    {
        return Ok(None);
    }
    let prefix = prefix(
        app,
        env,
        reference_sha256,
        att.library_replay.as_ref(),
        request,
    )?;
    Ok(Some(cache::key(&prefix, &input)?))
}

/// In the transaction that records a run: a pass or a fail supersedes the candidate's earlier
/// verdicts, and an ordinary run's verdict may answer later identical inputs under `key`. A fault
/// changes nothing.
pub async fn record(
    tx: &mut Transaction<'_, Postgres>,
    candidate: uuid::Uuid,
    verification: uuid::Uuid,
    att: &Attestation,
    key: Option<&str>,
) -> anyhow::Result<()> {
    use qed_core::run::RunResult;
    if !matches!(att.claim.result, RunResult::Pass | RunResult::Fail) {
        return Ok(());
    }
    cache::supersede(tx, candidate).await?;
    if let Some(key) = key {
        cache::record(tx, verification, key).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
