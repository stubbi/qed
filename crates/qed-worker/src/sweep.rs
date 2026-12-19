//! Re-verification sweeps: when an environment changes (a new Lean or Mathlib release, a new kernel
//! profile), and a random sample every day, candidates are verified again. Candidates whose last
//! run ended in a fault, which is no verdict, are tried again every six hours and when a new worker
//! or verifier starts, except those whose inputs QED's input policy refused under the verifier
//! that runs the sweep (`qed_core::refusal`). Once for each library image QED takes as given,
//! public candidates whose last run there passed but counted no kernel, for want of a basis for
//! the library, run again ([`library_given`], ADR 0058). A sweep enqueues verify jobs; their runs
//! are new verifications beside the old ones, and nothing earlier is changed. Housekeeping
//! schedules them ([`schedule`]).

use qed_core::db::jobs::{self, NewJob};
use qed_core::db::registry::CandidateInput;
use serde_json::json;
use sqlx::Row;

use crate::app::App;

/// Enqueue verify jobs for `candidates` (ids), in `environment` when it is given. The idempotency
/// key holds the sweep and the candidate's input generation, so a sweep that runs twice queues each
/// candidate once, and a candidate whose payload changed is queued again. Returns how many jobs
/// are new; only their candidates become `queued`, and only those whose run will not be elsewhere
/// (`registry::begin_run`).
pub async fn enqueue_verify(
    pool: &sqlx::PgPool,
    candidates: &[uuid::Uuid],
    sweep: &str,
    priority: i32,
    environment: Option<&str>,
) -> anyhow::Result<usize> {
    let mut n = 0;
    for c in candidates {
        let Some(row) = sqlx::query(
            "select cost_class, payload, input_generation from candidates
             where id = $1 and source_id <> 'verification-requests' and state not in ('skipped', 'parked')",
        )
        .bind(c)
        .fetch_optional(pool)
        .await?
        else {
            continue;
        };
        let (j, input) = verify_job(&row, *c, sweep, priority, environment)?;
        let (_, new) = jobs::enqueue_new(pool, j).await?;
        if !new {
            continue;
        }
        n += 1;
        if let Some(e) = environment
            && qed_core::db::registry::pass_environment(pool, input)
                .await?
                .is_some_and(|p| p != e)
        {
            continue;
        }
        sqlx::query("update candidates set state = 'queued', updated_at = now()
                     where id = $1 and input_generation = $2 and state in ('new', 'verified', 'failed', 'fault')")
            .bind(c)
            .bind(input.generation)
            .execute(pool)
            .await?;
    }
    Ok(n)
}

/// The verify job a sweep queues for a candidate row (`cost_class`, `payload`,
/// `input_generation`). The idempotency key holds the sweep and the input generation.
fn verify_job(
    row: &sqlx::postgres::PgRow,
    c: uuid::Uuid,
    sweep: &str,
    priority: i32,
    environment: Option<&str>,
) -> anyhow::Result<(NewJob<'static>, CandidateInput)> {
    let class: String = row.try_get("cost_class")?;
    let generation: i64 = row.try_get("input_generation")?;
    let input = CandidateInput { id: c, generation };
    let mut body = json!({"candidate": c.to_string(), "input_generation": generation});
    if let Some(e) = environment {
        body["environment"] = json!(e);
    }
    let mut j = NewJob::new("verify", body);
    j.idempotency_key = Some(if generation == 0 {
        // Keep the existing idempotency key for candidates whose inputs predate generations.
        let payload: serde_json::Value = row.try_get("payload")?;
        let digest = qed_core::sha256_hex(payload.to_string().as_bytes());
        format!("verify:{c}:{sweep}:{}", &digest[..12])
    } else {
        format!("verify:{c}:{sweep}:generation-{generation}")
    });
    j.priority = priority;
    j.cost_class = match class.as_str() {
        "S" => "S",
        "L" => "L",
        "XL" => "XL",
        _ => "M",
    };
    Ok((j, input))
}

/// How often candidates whose run ended in a fault are tried again.
pub const FAULT_RETRY_SECS: i64 = 6 * 3600;

/// Queue one more attempt for each candidate whose last run ended in a fault and that no verify
/// job is still working on, at most `limit`, the longest waiting first. A fault says the
/// infrastructure failed, so once it is fixed the candidate gets its verdict without anyone
/// asking. One attempt per sweep, so a fault that persists costs one run every six hours. The
/// attempt is batch work, whoever sent the candidate: nobody is known to watch it, and a draft that
/// always faults would otherwise take a slot ahead of new checks on every sweep. Someone who sends
/// the draft again makes the attempt interactive (`native::enqueue`). Returns how many were queued.
pub async fn retry_faults(pool: &sqlx::PgPool, sweep: &str, limit: i64) -> anyhow::Result<usize> {
    retry_faults_under(pool, sweep, limit, None).await
}

/// [`retry_faults`], leaving out each candidate whose current inputs were refused by the input
/// policy (`qed_core::refusal::INPUT_POLICY`) under `verifier`, the verifier the sweeping worker
/// runs (`crate::refusal::verifier`): they would be refused again. A refusal under another policy
/// or verifier leaves nothing out, so a new one runs each refused candidate once more, and its
/// refusal then counts. Every other fault is tried again as before. `None` leaves nothing out.
pub async fn retry_faults_under(
    pool: &sqlx::PgPool,
    sweep: &str,
    limit: i64,
    verifier: Option<&str>,
) -> anyhow::Result<usize> {
    let ids: Vec<uuid::Uuid> = sqlx::query_scalar(
        "select c.id from candidates c
         where c.source_id <> 'verification-requests' and c.state = 'fault'
           and not exists (select 1 from input_refusals r
               where r.candidate_id = c.id and r.input_generation = c.input_generation
                 and r.policy = $2 and r.verifier = $3)
         order by c.updated_at limit $1",
    )
    .bind(limit)
    .bind(qed_core::refusal::INPUT_POLICY)
    .bind(verifier)
    .fetch_all(pool)
    .await?;
    let mut n = 0;
    for c in ids {
        let mut tx = pool.begin().await?;
        // Under the candidate's lock, which `learn::retry_fault` also takes, so a learner's
        // resubmission and this sweep never both queue a run.
        let Some(row) = sqlx::query(
            "select cost_class, payload, input_generation from candidates c
             where id = $1 and source_id <> 'verification-requests' and state = 'fault'
               and not exists (select 1 from input_refusals r
                   where r.candidate_id = c.id and r.input_generation = c.input_generation
                     and r.policy = $2 and r.verifier = $3)
             for update",
        )
        .bind(c)
        .bind(qed_core::refusal::INPUT_POLICY)
        .bind(verifier)
        .fetch_optional(&mut *tx)
        .await?
        else {
            continue;
        };
        // The job that faulted may still be waiting out its backoff.
        let busy: bool = sqlx::query_scalar(
            "select exists (select 1 from jobs where kind = 'verify'
                and state in ('queued', 'running') and payload->>'candidate' = $1)",
        )
        .bind(c.to_string())
        .fetch_one(&mut *tx)
        .await?;
        if busy {
            continue;
        }
        let (mut j, input) = verify_job(&row, c, sweep, 150, None)?;
        j.max_attempts = 1;
        let queued = sqlx::query(
            "insert into jobs (kind, payload, priority, idempotency_key, max_attempts, cost_class)
             values ($1, $2, $3, $4, $5, $6)
             on conflict (idempotency_key) where idempotency_key is not null do nothing",
        )
        .bind(j.kind)
        .bind(&j.payload)
        .bind(j.priority)
        .bind(&j.idempotency_key)
        .bind(j.max_attempts)
        .bind(j.cost_class)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if queued == 0 {
            continue;
        }
        sqlx::query(
            "update candidates set state = 'queued', updated_at = now()
             where id = $1 and input_generation = $2",
        )
        .bind(c)
        .bind(input.generation)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        n += 1;
    }
    Ok(n)
}

/// A sweep job: `{"reason": "environment", "environment": "<id>"}` re-verifies, in that
/// environment, every candidate whose latest QED verification used another environment of the same
/// toolchain; `{"reason": "sample", "size": N}` re-verifies N random verified candidates in their
/// own environment; `{"reason": "library-given", "environment": "<id>", "digest": "<sha256>"}`
/// runs [`library_given`] for that image, when QED takes it as given.
pub async fn run(app: &App, job: &jobs::Job) -> anyhow::Result<()> {
    let reason = job.payload["reason"].as_str().unwrap_or("sample");
    let env = job.payload["environment"].as_str();
    if let ("library-given", Some(env)) = (reason, env) {
        let sweep = format!("sweep-{}", job.id);
        let Some(digest) = job.payload["digest"].as_str().filter(|d| {
            qed_core::library_basis::basis_of_digest(env, d)
                == qed_core::library_basis::Basis::Given
        }) else {
            tracing::info!(
                reason,
                environment = env,
                "sweep: QED does not take the image it names as given"
            );
            jobs::complete_claimed(&app.pool, job.id, &app.config.worker_id, job.locked_at).await?;
            return Ok(());
        };
        let n = library_given(&app.pool, env, digest, &sweep, LIBRARY_GIVEN_PAGE).await?;
        tracing::info!(reason, environment = env, enqueued = n, "sweep");
        jobs::complete_claimed(&app.pool, job.id, &app.config.worker_id, job.locked_at).await?;
        return Ok(());
    }
    if reason == "faults" {
        let verifier = crate::refusal::verifier(app);
        let sweep = format!("sweep-{}", job.id);
        let n = retry_faults_under(&app.pool, &sweep, 200, Some(&verifier)).await?;
        tracing::info!(reason, enqueued = n, "sweep");
        jobs::complete_claimed(&app.pool, job.id, &app.config.worker_id, job.locked_at).await?;
        return Ok(());
    }
    let ids: Vec<uuid::Uuid> = match (reason, env) {
        ("environment", Some(env)) => {
            let Some((e, _, _)) = app.environments.by_id.get(env) else {
                anyhow::bail!("the sweep names environment {env}, which this worker does not have");
            };
            let Some(toolchain) = sweep_toolchain(e) else {
                tracing::info!(
                    reason,
                    environment = env,
                    "sweep: not for an environment whose runs take a library as given"
                );
                jobs::complete_claimed(&app.pool, job.id, &app.config.worker_id, job.locked_at)
                    .await?;
                return Ok(());
            };
            sqlx::query(
                "select c.id from candidates c
                 join lateral (select v.environment_id from verifications v
                               where v.candidate_id = c.id and v.runner = 'qed'
                                 and v.candidate_input_generation = c.input_generation
                               order by v.finished_at desc limit 1) last on true
                 join environments e on e.id = last.environment_id
                 where c.source_id <> 'verification-requests' and c.state in ('verified', 'failed') and last.environment_id <> $1 and e.toolchain = $2",
            )
            .bind(env)
            .bind(toolchain)
            .fetch_all(&app.pool)
            .await?
            .iter()
            .map(|r| r.try_get("id"))
            .collect::<Result<_, _>>()?
        }
        _ => {
            // Candidates a listed theorem rests on, each in the environment of that listing.
            let size = job.payload["size"].as_i64().unwrap_or(20);
            let tag = format!("sweep-{}", job.id);
            let mut n = 0;
            for (c, env) in qed_core::db::registry::sample_candidates(&app.pool, size).await? {
                n += enqueue_verify(&app.pool, &[c], &tag, 200, Some(&env)).await?;
            }
            tracing::info!(reason, enqueued = n, "sweep");
            jobs::complete_claimed(&app.pool, job.id, &app.config.worker_id, job.locked_at).await?;
            return Ok(());
        }
    };
    let tag = format!("sweep-{}", job.id);
    let n = enqueue_verify(&app.pool, &ids, &tag, 200, env).await?;
    tracing::info!(reason, enqueued = n, "sweep");
    jobs::complete_claimed(&app.pool, job.id, &app.config.worker_id, job.locked_at).await?;
    Ok(())
}

/// Queue one more run of each public candidate whose latest QED run in `environment` passed but
/// counted no kernel, because its record names no basis for the library it took as given
/// (`listing::library_without_basis`): it was recorded before QED took the environment's library
/// image `digest` as given (ADR 0058), and no replay set covered the image then (ADR 0048). Its new
/// run records the basis and is judged by its counted kernels. The sweep runs once for each image
/// QED takes as given, so when a change swaps the digest `GIVEN` names for an environment, every
/// public run there that passed on the old image has no basis any more and runs again on the new
/// one. A candidate a verify job already works on is left to that job. Private batch items are not
/// candidates of this kind: their client submits them again (ADR 0045).
///
/// The query leaves out, in SQL, each run whose sealed record already takes the mounted image at
/// `digest` as given, and reads the rest by candidate id, `page` at a time
/// ([`LIBRARY_GIVEN_PAGE`] for a sweep job), so a pass never holds more than a page of
/// attestations. Returns how many jobs were queued; the idempotency key of [`enqueue_verify`]
/// queues each candidate once for each `sweep`.
pub async fn library_given(
    pool: &sqlx::PgPool,
    environment: &str,
    digest: &str,
    sweep: &str,
    page: i64,
) -> anyhow::Result<usize> {
    let mut after = uuid::Uuid::nil();
    let mut n = 0;
    loop {
        let rows: Vec<(uuid::Uuid, serde_json::Value)> = sqlx::query_as(
            "select c.id, last.attestation from candidates c
             join lateral (select v.environment_id, v.result, v.attestation from verifications v
                           where v.candidate_id = c.id and v.runner = 'qed'
                             and v.candidate_input_generation = c.input_generation
                           order by v.finished_at desc, v.created_at desc limit 1) last on true
             where c.id > $3 and c.visibility = 'public' and c.source_id <> 'verification-requests'
               and c.state not in ('skipped', 'parked')
               and last.environment_id = $1 and last.result = 'pass'
               and not coalesce(
                     last.attestation->'environment'->'library'->>'basis' = 'given'
                     and last.attestation->'environment'->'library'->>'decision' <> ''
                     and last.attestation->'environment'->'library'->>'note' <> ''
                     and last.attestation->'environment'->'library'->>'image'
                         = last.attestation->'environment'->'images'->>'environment'
                     and last.attestation->'environment'->'images'->>'environment'
                         like '_%@sha256:' || $2,
                     false)
               and not exists (select 1 from jobs j where j.kind = 'verify'
                               and j.state in ('queued', 'running')
                               and j.payload->>'candidate' = c.id::text)
             order by c.id limit $4",
        )
        .bind(environment)
        .bind(digest)
        .bind(after)
        .bind(page)
        .fetch_all(pool)
        .await?;
        let Some((last, _)) = rows.last() else {
            break;
        };
        after = *last;
        let full = rows.len() as i64 >= page;
        let ids: Vec<uuid::Uuid> = rows
            .into_iter()
            .filter(|(_, a)| {
                serde_json::from_value::<qed_core::attestation::Attestation>(a.clone())
                    .is_ok_and(|a| qed_core::listing::library_without_basis(&a))
            })
            .map(|(c, _)| c)
            .collect();
        n += enqueue_verify(pool, &ids, sweep, 200, Some(environment)).await?;
        if !full {
            break;
        }
    }
    Ok(n)
}

/// How many candidates one query of a `library-given` sweep job reads ([`library_given`]).
pub const LIBRARY_GIVEN_PAGE: i64 = 500;

/// The library environments whose image QED takes as given (`library_basis::GIVEN`), by id with
/// the image's digest: each gets one [`library_given`] sweep.
fn given_libraries(environments: &crate::config::Environments) -> Vec<(&str, &str)> {
    environments
        .by_id
        .iter()
        .filter_map(|(id, (env, _, _))| {
            let image = env.images.get("environment")?;
            let digest = qed_core::library_replay::image_sha256(image)?;
            (qed_core::library_basis::basis_of_digest(id, digest)
                == qed_core::library_basis::Basis::Given)
                .then_some((id.as_str(), digest))
        })
        .collect()
}

/// Whether a new environment gets an environment sweep. Not one whose counted kernels replay modules
/// on top of a library's compiled modules (ADR 0021): its runs list only on a basis for the library
/// (ADR 0058, [`library_given`]), and a pass there would become the candidate's pass environment
/// (`registry::pass_environment`), so a rejection in the environment of its listing would no longer
/// take the listing back.
fn swept(env: &qed_verify::env::Environment) -> bool {
    env.packages.is_empty()
        || !env
            .kernels
            .iter()
            .any(|k| k.counts && k.input == qed_verify::env::KernelInput::Module)
}

/// The toolchain an environment sweep re-verifies candidates of, or none where [`swept`] allows no
/// sweep.
fn sweep_toolchain(env: &qed_verify::env::Environment) -> Option<&str> {
    swept(env).then_some(env.toolchain.as_str())
}

/// The environments that get an environment sweep, by id.
fn environment_sweeps(environments: &crate::config::Environments) -> Vec<&str> {
    environments
        .by_id
        .iter()
        .filter(|(_, (env, _, _))| swept(env))
        .map(|(id, _)| id.as_str())
        .collect()
}

/// Queue the sweeps that are due: one per environment this worker has that [`swept`] allows, the
/// first time it sees it, and a sample every `QED_SWEEP_SAMPLE_SECS` (a day by default).
/// Idempotency keys make each one happen once however many workers call this.
pub async fn schedule(app: &App) -> anyhow::Result<usize> {
    let mut n = 0;
    for id in environment_sweeps(&app.environments) {
        let mut j = NewJob::new("sweep", json!({"reason": "environment", "environment": id}));
        j.idempotency_key = Some(format!("sweep:environment:{id}"));
        j.cost_class = "S";
        j.priority = 300;
        n += usize::from(jobs::enqueue_new(&app.pool, j).await?.1);
    }
    // Once for each library image QED takes as given, whichever worker sees it first.
    for (id, digest) in given_libraries(&app.environments) {
        let mut j = NewJob::new(
            "sweep",
            json!({"reason": "library-given", "environment": id, "digest": digest}),
        );
        j.idempotency_key = Some(format!("sweep:library-given:{id}:{digest}"));
        j.cost_class = "S";
        j.priority = 300;
        n += usize::from(jobs::enqueue_new(&app.pool, j).await?.1);
    }
    let every = app.config.sweep_sample_secs.max(60);
    let slot = chrono::Utc::now().timestamp() / every as i64;
    let mut j = NewJob::new(
        "sweep",
        json!({"reason": "sample", "size": app.config.sweep_sample_size}),
    );
    j.idempotency_key = Some(format!("sweep:sample:{every}:{slot}"));
    j.cost_class = "S";
    j.priority = 300;
    n += usize::from(jobs::enqueue_new(&app.pool, j).await?.1);
    let slot = chrono::Utc::now().timestamp() / FAULT_RETRY_SECS;
    // Also once for each new worker or verifier: a fix for a fault usually arrives as one, and
    // its candidates should not wait for the next six-hour slot.
    let deployed = deploy_key(
        qed_core::build::BuildInfo::current().commit,
        &app.config.verify_image,
    );
    for key in [format!("sweep:faults:{slot}"), deployed] {
        let mut j = NewJob::new("sweep", json!({"reason": "faults"}));
        j.idempotency_key = Some(key);
        j.cost_class = "S";
        j.priority = 300;
        n += usize::from(jobs::enqueue_new(&app.pool, j).await?.1);
    }
    Ok(n)
}

/// The fault sweep's key for one deployment: the worker's commit and the verifier image it runs.
fn deploy_key(commit: Option<&str>, verify_image: &str) -> String {
    let both = format!("{}|{verify_image}", commit.unwrap_or("development"));
    let digest = qed_core::sha256_hex(both.as_bytes());
    format!("sweep:faults:deploy:{}", &digest[..16])
}

#[cfg(test)]
mod deploy_tests {
    use super::{deploy_key, environment_sweeps, given_libraries, sweep_toolchain, swept};

    /// Review of #343, round 2: a library environment gets the `library-given` sweep only when
    /// the table of given images names both its id and the digest of the image it mounts. Another
    /// image under that id, the given image under another id, and an environment that mounts no
    /// image get none.
    #[test]
    fn only_a_given_environment_and_image_get_the_library_sweep() {
        let core: qed_verify::env::Environment = serde_json::from_str(include_str!(
            "../../../deploy/verify/environments/env-v4.33.1-core.json"
        ))
        .unwrap();
        let given = &qed_core::library_basis::GIVEN[0];
        let image = |digest: &str| format!("ghcr.io/stubbi/qed-env@sha256:{digest}");
        let reference = qed_verify::env::Reference {
            toolchain: core.toolchain.clone(),
            lean_githash: String::new(),
            export_sha256: String::new(),
            constants: Default::default(),
        };
        let mut environments = crate::config::Environments {
            by_id: Default::default(),
        };
        let other = "c".repeat(64);
        for (id, mounted) in [
            (given.environment, Some(image(given.image_sha256))),
            ("v4.33.1-fc-other", Some(image(given.image_sha256))),
            ("v4.33.1-mathlib-other", Some(image(&other))),
            ("v4.33.1-core", None),
        ] {
            let mut env = core.clone();
            env.id = id.into();
            if let Some(m) = mounted {
                env.images.insert("environment".into(), m);
            }
            environments
                .by_id
                .insert(env.id.clone(), (env, reference.clone(), String::new()));
        }
        assert_eq!(
            given_libraries(&environments),
            [(given.environment, given.image_sha256)]
        );
        // The same id at another digest, as after a rebuild, gets none until the table names it.
        let swapped = &mut environments.by_id.get_mut(given.environment).unwrap().0;
        swapped.images.insert("environment".into(), image(&other));
        assert!(given_libraries(&environments).is_empty());
    }

    #[test]
    fn no_environment_sweep_where_runs_take_a_library_as_given() {
        let core: qed_verify::env::Environment = serde_json::from_str(include_str!(
            "../../../deploy/verify/environments/env-v4.33.1-core.json"
        ))
        .unwrap();
        assert!(swept(&core), "a core environment is swept");
        let mut library = core.clone();
        library.packages.insert("mathlib".into(), "a".repeat(40));
        assert!(
            swept(&library),
            "fresh kernels check the library in the run"
        );
        (library.kernel_profile, library.kernels) = core.library_profile().unwrap();
        assert!(!swept(&library));
        assert_eq!(sweep_toolchain(&library), None);
        assert_eq!(sweep_toolchain(&core), Some(core.toolchain.as_str()));
        let reference = || qed_verify::env::Reference {
            toolchain: core.toolchain.clone(),
            lean_githash: String::new(),
            export_sha256: String::new(),
            constants: Default::default(),
        };
        let mut environments = crate::config::Environments {
            by_id: Default::default(),
        };
        library.id = "v4.33.1-library".into();
        for env in [&core, &library] {
            environments
                .by_id
                .insert(env.id.clone(), (env.clone(), reference(), String::new()));
        }
        assert_eq!(environment_sweeps(&environments), [core.id.as_str()]);
        let v436: qed_verify::env::Environment = serde_json::from_str(include_str!(
            "../../../deploy/verify/environments/env-v4.36.0-core.json"
        ))
        .unwrap();
        let mut library = v436.clone();
        library.packages.insert("mathlib".into(), "a".repeat(40));
        assert!(
            swept(&library),
            "export kernels check the library in the run"
        );
    }

    #[test]
    fn a_new_worker_or_verifier_retries_faults_once() {
        let a = deploy_key(Some("aaa"), "ghcr.io/stubbi/qed-verify@sha256:1");
        assert_eq!(
            a,
            deploy_key(Some("aaa"), "ghcr.io/stubbi/qed-verify@sha256:1")
        );
        assert_ne!(
            a,
            deploy_key(Some("bbb"), "ghcr.io/stubbi/qed-verify@sha256:1")
        );
        assert_ne!(
            a,
            deploy_key(Some("aaa"), "ghcr.io/stubbi/qed-verify@sha256:2")
        );
        assert!(a.starts_with("sweep:faults:deploy:") && a.len() == 36);
    }
}

#[cfg(test)]
mod claim_tests {
    use std::sync::Arc;

    use qed_verify::local::Sandbox;
    use qed_verify::pipeline::LocalExecutor;

    /// A sweep job whose claim's lease ran out, and that this worker claimed again since,
    /// completes nothing: the job is the later claim's (ADR 0053, decision 10).
    #[tokio::test]
    async fn a_sweep_whose_lease_ran_out_completes_nothing() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let app = crate::testing::app(
            &pool,
            root.path(),
            Arc::new(LocalExecutor::new(Sandbox::None)),
            None,
            "M=1",
        );
        let (stale, later) = crate::testing::claimed_twice(
            &pool,
            "sweep",
            serde_json::json!({"reason": "sample", "size": 0}),
        )
        .await;
        super::run(&app, &stale).await.unwrap();
        assert_eq!(crate::testing::job_state(&pool, later.id).await, "running");
        super::run(&app, &later).await.unwrap();
        assert_eq!(crate::testing::job_state(&pool, later.id).await, "done");
    }
}
