use super::*;
use crate::{
    db::{
        package_admission::reconcile_public_package_policy,
        package_capture_retry::{self as retry, CaptureAttempt, RetryProfile},
        roles::as_role,
    },
    package::{RegistryPolicy, RegistrySourceRule},
    run::StepVerdict,
};

async fn capture_fixture(
    pool: &PgPool,
    name: &str,
    verdict: StepVerdict,
) -> anyhow::Result<(ProjectFixture, RegistryPolicy)> {
    capture_fixture_refused(pool, name, verdict, None).await
}

/// A passing proof whose capture step ended `verdict`, and named the policy that refused it.
async fn capture_fixture_refused(
    pool: &PgPool,
    name: &str,
    verdict: StepVerdict,
    refused_by: Option<&str>,
) -> anyhow::Result<(ProjectFixture, RegistryPolicy)> {
    let proof = project_fixture_with(pool, name, None, |a| {
        let mut capture = a.steps.last().unwrap().clone();
        capture.idx += 1;
        capture.name = "capture:registry-package".into();
        capture.kind = StepKind::Analyze;
        capture.counts = false;
        capture.verdict = verdict;
        if let Some(policy) = refused_by {
            capture
                .outputs
                .insert(crate::refusal::OUTPUT.into(), policy.into());
        }
        a.steps.push(capture);
    })
    .await?;
    sqlx::query("update projects set licence='MIT' where id=$1")
        .bind(proof.project)
        .execute(pool)
        .await?;
    let rule = RegistrySourceRule {
        repository: format!("github.com/example/{name}"),
        commit: "a".repeat(40),
        subdirectory: String::new(),
        licence: "MIT".into(),
        licence_sha256: "b".repeat(64),
    };
    let policy = RegistryPolicy::from_values(&|name| match name {
        "QED_REGISTRY_STORE_SHA256" => Some("c".repeat(64)),
        "QED_REGISTRY_PUBLIC_SOURCES" => Some(serde_json::to_string(&[&rule]).unwrap()),
        "QED_REGISTRY_LOG_KEY_HEX" => Some(hex::encode(signer(1).1.as_bytes())),
        _ => None,
    })?
    .unwrap();
    reconcile_public_package_policy(pool, Some(&policy)).await?;
    Ok((proof, policy))
}

fn attempt<'a>(
    f: &ProjectFixture,
    rule: &'a RegistrySourceRule,
    materializing: bool,
) -> CaptureAttempt<'a> {
    CaptureAttempt {
        input: CandidateInput::initial(f.candidate),
        verification_id: f.verification,
        job_id: f.job,
        environment: "test-public",
        rule,
        materializing,
        refused: false,
    }
}

async fn due(pool: &PgPool, id: Uuid) -> anyhow::Result<()> {
    sqlx::query(
        "update registry_package_capture_retries set due_at=now()-interval '1 minute' where id=$1",
    )
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

async fn row(pool: &PgPool, id: Uuid) -> anyhow::Result<(String, String, i32, Option<Uuid>)> {
    Ok(sqlx::query_as("select state,last_outcome,retries,retry_job_id from registry_package_capture_retries where id=$1")
        .bind(id).fetch_one(pool).await?)
}

#[tokio::test]
async fn capture_storage_fault_is_recovered_only_twice_without_touching_original_verdict()
-> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let (f, policy) = capture_fixture(&pool, "retry-store", StepVerdict::Ok).await?;
    let worker = as_role(&pool, "qed_worker_access").await;
    let profile = RetryProfile {
        policy: &policy,
        profile_sha256: &"d".repeat(64),
        verifier: &"e".repeat(64),
    };
    let mut conn = worker.acquire().await?;
    let id = retry::record_attempt(&mut conn, profile, attempt(&f, &policy.sources[0], true))
        .await?
        .unwrap();
    drop(conn);
    assert_eq!(row(&pool, id).await?.0, "materializing");
    assert!(
        !retry::finish_attempt(&worker, id, f.verification, true).await?,
        "no durable pending capture"
    );
    assert!(retry::finish_attempt(&worker, id, f.verification, false).await?);
    assert_eq!(row(&pool, id).await?.1, "storage_fault");
    assert_eq!(
        retry::schedule(&worker, profile).await?.queued,
        0,
        "backoff"
    );
    due(&pool, id).await?;
    let busy: Uuid =
        sqlx::query_scalar("insert into jobs(kind,payload) values('verify',$1) returning id")
            .bind(serde_json::json!({"candidate":f.candidate}))
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        retry::schedule(&worker, profile).await?.queued,
        0,
        "ordinary job takes precedence"
    );
    sqlx::query("update jobs set state='done' where id=$1")
        .bind(busy)
        .execute(&pool)
        .await?;
    due(&pool, id).await?;
    for count in 1..=2 {
        assert_eq!(retry::schedule(&worker, profile).await?.queued, 1);
        let (state, _, tries, job) = row(&pool, id).await?;
        let job = job.unwrap();
        assert_eq!((state.as_str(), tries), ("recapture_queued", count));
        let (payload, max_attempts, priority, class): (serde_json::Value, i32, i32, String) =
            sqlx::query_as("select payload,max_attempts,priority,cost_class from jobs where id=$1")
                .bind(job)
                .fetch_one(&pool)
                .await?;
        assert_eq!(
            payload,
            serde_json::json!({"candidate":f.candidate,"input_generation":0,"environment":"test-public","registry_capture_retry":id})
        );
        assert_eq!((max_attempts, priority, class.as_str()), (1, 250, "M"));
        let input = CandidateInput::initial(f.candidate);
        assert!(
            retry::authorized_job(
                &worker,
                profile,
                id,
                job,
                input,
                "test-public",
                &policy.sources[0]
            )
            .await?
        );
        assert!(
            !retry::authorized_job(
                &worker,
                profile,
                id,
                Uuid::new_v4(),
                input,
                "test-public",
                &policy.sources[0]
            )
            .await?
        );
        assert!(
            !retry::authorized_job(
                &worker,
                profile,
                id,
                job,
                input,
                "other",
                &policy.sources[0]
            )
            .await?
        );
        assert_eq!(retry::schedule(&worker, profile).await?.queued, 0);
        // The job stopped before it could commit a new result. Force the next scheduler deadline.
        sqlx::query("update jobs set state='failed' where id=$1")
            .bind(job)
            .execute(&pool)
            .await?;
        due(&pool, id).await?;
    }
    assert_eq!(retry::schedule(&worker, profile).await?.exhausted, 1);
    assert_eq!(
        row(&pool, id).await?,
        ("exhausted".into(), "exhausted".into(), 2, None)
    );
    let mut conn = worker.acquire().await?;
    assert!(
        retry::record_attempt(&mut conn, profile, attempt(&f, &policy.sources[0], true))
            .await?
            .is_none(),
        "an independent sweep does not reset the budget"
    );
    let original: (String, String) =
        sqlx::query_as("select result,attestation_sha256 from verifications where id=$1")
            .bind(f.verification)
            .fetch_one(&pool)
            .await?;
    assert_eq!(original, ("pass".into(), f.attestation.attestation_sha256));
    let original_job: String = sqlx::query_scalar("select state from jobs where id=$1")
        .bind(f.job)
        .fetch_one(&pool)
        .await?;
    assert_eq!(original_job, "done");
    Ok(())
}

#[tokio::test]
async fn recapture_refuses_scope_generation_and_policy_changes() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let (f, policy) = capture_fixture(&pool, "retry-scope", StepVerdict::Fault).await?;
    let worker = as_role(&pool, "qed_worker_access").await;
    let profile = RetryProfile {
        policy: &policy,
        profile_sha256: &"d".repeat(64),
        verifier: &"e".repeat(64),
    };
    let mut conn = worker.acquire().await?;
    assert!(
        retry::record_attempt(&mut conn, profile, attempt(&f, &policy.sources[0], true))
            .await?
            .is_none(),
        "capture fault does not attest bytes"
    );
    let id = retry::record_attempt(&mut conn, profile, attempt(&f, &policy.sources[0], false))
        .await?
        .unwrap();
    drop(conn);
    assert_eq!(row(&pool, id).await?.1, "capture_fault");
    due(&pool, id).await?;
    assert_eq!(retry::schedule(&worker, profile).await?.queued, 1);
    let job = row(&pool, id).await?.3.unwrap();
    let input = CandidateInput::initial(f.candidate);
    assert!(
        retry::authorized_job(
            &worker,
            profile,
            id,
            job,
            input,
            "test-public",
            &policy.sources[0]
        )
        .await?
    );
    reconcile_public_package_policy(&pool, None).await?;
    assert!(
        !retry::authorized_job(
            &worker,
            profile,
            id,
            job,
            input,
            "test-public",
            &policy.sources[0]
        )
        .await?
    );
    reconcile_public_package_policy(&pool, Some(&policy)).await?;
    let owner: Uuid = sqlx::query_scalar("insert into identities(kind,handle,display_name) values('agent','retry-owner','retry-owner') returning id").fetch_one(&pool).await?;
    sqlx::query("update candidates set owner_id=$2 where id=$1")
        .bind(f.candidate)
        .bind(owner)
        .execute(&pool)
        .await?;
    assert!(
        !retry::authorized_job(
            &worker,
            profile,
            id,
            job,
            input,
            "test-public",
            &policy.sources[0]
        )
        .await?
    );
    sqlx::query("update candidates set owner_id=null,payload='{\"changed\":true}' where id=$1")
        .bind(f.candidate)
        .execute(&pool)
        .await?;
    assert!(
        !retry::authorized_job(
            &worker,
            profile,
            id,
            job,
            input,
            "test-public",
            &policy.sources[0]
        )
        .await?
    );
    sqlx::query("update jobs set state='done' where id=$1")
        .bind(job)
        .execute(&pool)
        .await?;
    due(&pool, id).await?;
    assert_eq!(retry::schedule(&worker, profile).await?.ineligible, 1);
    assert_eq!(row(&pool, id).await?.0, "ineligible");
    Ok(())
}

#[tokio::test]
async fn interrupted_materialization_is_recovered_after_grace_period() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let (f, policy) = capture_fixture(&pool, "retry-interrupted", StepVerdict::Ok).await?;
    let worker = as_role(&pool, "qed_worker_access").await;
    let profile = RetryProfile {
        policy: &policy,
        profile_sha256: &"d".repeat(64),
        verifier: &"e".repeat(64),
    };
    let mut conn = worker.acquire().await?;
    let id = retry::record_attempt(&mut conn, profile, attempt(&f, &policy.sources[0], true))
        .await?
        .unwrap();
    drop(conn);
    assert_eq!(retry::schedule(&worker, profile).await?.queued, 0);
    due(&pool, id).await?;
    // Two worker replicas cannot independently allocate the same retry.
    let (a, b) = tokio::join!(
        retry::schedule(&worker, profile),
        retry::schedule(&worker, profile)
    );
    assert_eq!(a?.queued + b?.queued, 1);
    assert_eq!(row(&pool, id).await?.1, "interrupted");
    Ok(())
}

async fn refused_under(pool: &PgPool, id: Uuid) -> anyhow::Result<Option<String>> {
    Ok(
        sqlx::query_scalar(
            "select refused_under from registry_package_capture_retries where id=$1",
        )
        .bind(id)
        .fetch_one(pool)
        .await?,
    )
}

/// The import-observation refusal of #254: the proof passed, and the capture policy refused the
/// package's import views ("ordinary package import role or relative order differs"). The same
/// source, inputs and build profile are refused again, so no recapture is scheduled under the
/// verifier that refused it, however often the ledger is read. Another verifier gets one
/// recapture, outside the retry budget; refused again, it waits for the next verifier. A
/// transient capture fault stays retried (`recapture_refuses_scope_generation_and_policy_changes`).
#[tokio::test]
async fn a_refused_capture_is_recaptured_once_per_verifier() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let (f, policy) = capture_fixture_refused(
        &pool,
        "retry-refused",
        StepVerdict::Fault,
        Some(crate::refusal::CAPTURE_POLICY),
    )
    .await?;
    let worker = as_role(&pool, "qed_worker_access").await;
    let first = RetryProfile {
        policy: &policy,
        profile_sha256: &"d".repeat(64),
        verifier: &"e".repeat(64),
    };
    let second = RetryProfile {
        verifier: &"f".repeat(64),
        ..first
    };
    let refused = CaptureAttempt {
        refused: true,
        ..attempt(&f, &policy.sources[0], false)
    };
    let mut conn = worker.acquire().await?;
    let id = retry::record_attempt(&mut conn, first, refused)
        .await?
        .unwrap();
    assert!(
        retry::record_attempt(
            &mut conn,
            first,
            CaptureAttempt {
                refused: true,
                ..attempt(&f, &policy.sources[0], false)
            }
        )
        .await?
        .is_none(),
        "the same run again changes nothing"
    );
    drop(conn);
    assert_eq!(
        row(&pool, id).await?,
        ("refused".into(), "refused".into(), 0, None)
    );
    assert_eq!(
        refused_under(&pool, id).await?.as_deref(),
        Some(first.verifier)
    );
    due(&pool, id).await?;
    for _ in 0..2 {
        assert_eq!(
            retry::schedule(&worker, first).await?,
            retry::RetryTick::default(),
            "not under the verifier that refused it"
        );
    }
    let tick = retry::schedule(&worker, second).await?;
    assert_eq!(tick.queued, 1);
    let (state, outcome, tries, job) = row(&pool, id).await?;
    assert_eq!(
        (state.as_str(), outcome.as_str(), tries),
        ("recapture_queued", "refused", 0),
        "outside the retry budget"
    );
    let job = job.unwrap();
    let key: String = sqlx::query_scalar("select idempotency_key from jobs where id=$1")
        .bind(job)
        .fetch_one(&pool)
        .await?;
    assert_eq!(
        key,
        format!("registry-recapture:{id}:refused:{}", second.verifier)
    );
    assert_eq!(retry::schedule(&worker, second).await?.queued, 0);
    // The recapture's run is refused again, under the second verifier.
    sqlx::query("update runs set job_id=$1 where verification_id=$2")
        .bind(job)
        .bind(f.verification)
        .execute(&pool)
        .await?;
    let mut conn = worker.acquire().await?;
    assert_eq!(
        retry::record_attempt(
            &mut conn,
            second,
            CaptureAttempt {
                refused: true,
                job_id: job,
                ..attempt(&f, &policy.sources[0], false)
            }
        )
        .await?,
        Some(id)
    );
    drop(conn);
    sqlx::query("update jobs set state='done' where id=$1")
        .bind(job)
        .execute(&pool)
        .await?;
    assert_eq!(
        row(&pool, id).await?,
        ("refused".into(), "refused".into(), 0, None)
    );
    assert_eq!(
        refused_under(&pool, id).await?.as_deref(),
        Some(second.verifier)
    );
    assert_eq!(
        retry::schedule(&worker, second).await?,
        retry::RetryTick::default()
    );
    let verdict: String = sqlx::query_scalar("select result from verifications where id=$1")
        .bind(f.verification)
        .fetch_one(&pool)
        .await?;
    assert_eq!(
        verdict, "pass",
        "a refused capture is no verdict on the proof"
    );
    Ok(())
}
