//! Tests of the held private trial against the actual batch API and worker access role.
use super::*;

async fn worker_tx(pool: &sqlx::PgPool) -> Transaction<'static, Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("set local role qed_worker_access")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

#[tokio::test]
async fn research_dependency_marker_cannot_enter_ordinary_persistence() -> anyhow::Result<()> {
    let Some(pool) = crate::db::testdb::pool().await else {
        return Ok(());
    };
    sqlx::query("insert into environments (id,toolchain) values ('v4.36.0-00000000','test')")
        .execute(&pool)
        .await?;
    let run = Uuid::new_v4();
    crate::db::runs::create_run(&pool, run, None, None, "pair", "qed", "v4.36.0-00000000").await?;
    let mut a = crate::attestation::tests::sample();
    a.run.run_id = run.to_string();
    let mut raw = serde_json::to_value(a)?;
    raw["research_dependency"] = serde_json::json!({
        "schema": "qed.research-dependency/v1",
        "bundle_sha256": "a".repeat(64),
        "check_report_sha256": "b".repeat(64),
    });
    let attestation: Attestation = serde_json::from_value(raw)?;
    let attestation = attestation.seal()?;
    let mut tx = worker_tx(&pool).await;
    let result = record(&mut tx, run, None, None, &attestation, &[], &[]).await;
    assert!(
        result.is_err(),
        "ordinary recording must reject the research marker"
    );
    tx.commit().await?;
    let count: i64 = sqlx::query_scalar("select count(*) from verifications")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 0);
    Ok(())
}

struct TrialFixture {
    owner: Uuid,
    other_owner: Uuid,
    token: String,
    other_token: String,
    batch: Uuid,
    job: Uuid,
    candidate: Uuid,
    run: Uuid,
    attestation: Attestation,
    marker: ResearchDependencyEvidence,
}

async fn private_trial_fixture(pool: &sqlx::PgPool) -> anyhow::Result<TrialFixture> {
    use crate::db::verification_batches as batches;
    sqlx::query("insert into environments (id,toolchain) values ('v4.36.0-00000000','test')")
        .execute(pool)
        .await?;
    let mut clients = Vec::new();
    for (name, letter) in [("trial-owner", "a"), ("other-owner", "b")] {
        let owner: Uuid = sqlx::query_scalar(
            "insert into identities(kind,handle,display_name) values ('person',$1,$1) returning id",
        )
        .bind(name)
        .fetch_one(pool)
        .await?;
        let token = format!("qedv_{}", letter.repeat(64));
        batches::issue(
            pool,
            batches::Grant {
                owner,
                environments: &["v4.36.0-00000000".into()],
                items_per_hour: Some(2),
                in_flight: Some(1),
                bytes_per_hour: Some(100000),
                by: "test",
            },
            &crate::sha256_hex(token.as_bytes()),
        )
        .await?;
        clients.push((owner, token));
    }
    let (owner, token) = clients.remove(0);
    let (other_owner, other_token) = clients.remove(0);
    let request = serde_json::from_value(serde_json::json!({
        "schema":"qed.verification-batch/v1", "request_id":Uuid::new_v4().to_string(),
        "items":[{"key":"trial", "environment":"v4.36.0-00000000", "input":{
            "kind":"pair", "challenge":[{"module":"Stmt","path":"Stmt.lean","text":"theorem main : True := True.intro"}],
            "solution":{"path":"Proof.lean","text":"import Stmt\ntheorem solution : True := True.intro"},
            "comparison":{"kind":"statement","module":"Stmt","target":"main","result":"solution","polarity":"proof"}
        }}]
    }))?;
    let batch = batches::submit(pool, &token, &request).await?.0;
    let candidate = batches::status(pool, &token, batch).await?.items[0].id;
    let job = crate::db::jobs::claim(pool, "trial-worker", &["verify".into()], &["M".into()], 300)
        .await?
        .expect("submitted batch job")
        .id;
    assert!(
        registry::begin_run(pool, CandidateInput::initial(candidate), "v4.36.0-00000000")
            .await?
            .is_some()
    );
    let run = Uuid::new_v4();
    crate::db::runs::create_run(
        pool,
        run,
        Some(candidate),
        Some(job),
        "pair",
        "qed",
        "v4.36.0-00000000",
    )
    .await?;
    let marker = ResearchDependencyEvidence {
        schema: "qed.research-dependency/v1".into(),
        bundle_sha256: "a".repeat(64),
        check_report_sha256: "b".repeat(64),
    };
    let mut attestation = crate::attestation::tests::sample();
    attestation.run.run_id = run.to_string();
    let Subject::Pair(pair) = &mut attestation.subject else {
        panic!("pair fixture")
    };
    pair.source = "verification-requests".into();
    pair.external_id = candidate.to_string();
    attestation.research_dependency = Some(marker.clone());
    Ok(TrialFixture {
        owner,
        other_owner,
        token,
        other_token,
        batch,
        job,
        candidate,
        run,
        attestation: attestation.seal()?,
        marker,
    })
}

fn trial_intent(f: &TrialFixture) -> RecordIntent<'_> {
    RecordIntent::PrivateDependencyTrial {
        owner_id: f.owner,
        job_id: f.job,
        expected: Some(&f.marker),
    }
}

async fn assert_no_trial_rows(pool: &sqlx::PgPool) -> anyhow::Result<()> {
    let count: i64 = sqlx::query_scalar("select count(*) from verifications")
        .fetch_one(pool)
        .await?;
    assert_eq!(count, 0);
    let count: i64 = sqlx::query_scalar("select count(*) from log_entries")
        .fetch_one(pool)
        .await?;
    assert_eq!(count, 0);
    Ok(())
}

#[tokio::test]
async fn selected_research_dependency_cannot_record_missing_or_wrong_marker() -> anyhow::Result<()>
{
    let Some(pool) = crate::db::testdb::pool().await else {
        return Ok(());
    };
    let f = private_trial_fixture(&pool).await?;
    let mut missing = f.attestation.clone();
    missing.research_dependency = None;
    let missing = missing.seal()?;
    let mut wrong = f.attestation.clone();
    wrong.research_dependency.as_mut().unwrap().bundle_sha256 = "c".repeat(64);
    let wrong = wrong.seal()?;
    for (att, intent) in [
        (&missing, trial_intent(&f)),
        (&wrong, trial_intent(&f)),
        (
            &f.attestation,
            RecordIntent::PrivateDependencyTrial {
                owner_id: f.owner,
                job_id: f.job,
                expected: None,
            },
        ),
        (
            &missing,
            RecordIntent::PrivateDependencyTrial {
                owner_id: f.owner,
                job_id: f.job,
                expected: None,
            },
        ),
        (&f.attestation, RecordIntent::Ordinary),
    ] {
        let mut tx = worker_tx(&pool).await;
        assert!(
            record_with_intent(
                &mut tx,
                f.run,
                Some(CandidateInput::initial(f.candidate)),
                None,
                att,
                &[],
                &[],
                intent
            )
            .await
            .is_err()
        );
        tx.commit().await?;
        assert_no_trial_rows(&pool).await?;
    }
    Ok(())
}

#[tokio::test]
async fn research_dependency_trial_requires_exact_private_batch_identity() -> anyhow::Result<()> {
    let Some(pool) = crate::db::testdb::pool().await else {
        return Ok(());
    };
    let f = private_trial_fixture(&pool).await?;
    for (input, run, project, intent) in [
        (
            Some(CandidateInput::initial(f.candidate)),
            f.run,
            None,
            RecordIntent::PrivateDependencyTrial {
                owner_id: f.other_owner,
                job_id: f.job,
                expected: Some(&f.marker),
            },
        ),
        (
            Some(CandidateInput::initial(f.candidate)),
            f.run,
            None,
            RecordIntent::PrivateDependencyTrial {
                owner_id: f.owner,
                job_id: Uuid::new_v4(),
                expected: Some(&f.marker),
            },
        ),
        (
            Some(CandidateInput::initial(f.candidate)),
            Uuid::new_v4(),
            None,
            trial_intent(&f),
        ),
        (
            Some(CandidateInput::initial(f.candidate)),
            f.run,
            Some(Uuid::new_v4()),
            trial_intent(&f),
        ),
        (
            Some(CandidateInput {
                id: f.candidate,
                generation: 99,
            }),
            f.run,
            None,
            trial_intent(&f),
        ),
        (None, f.run, None, trial_intent(&f)),
    ] {
        let mut tx = worker_tx(&pool).await;
        assert!(
            record_with_intent(
                &mut tx,
                run,
                input,
                project,
                &f.attestation,
                &[],
                &[],
                intent
            )
            .await
            .is_err()
        );
        tx.commit().await?;
        assert_no_trial_rows(&pool).await?;
    }
    // A selected trial cannot turn an inconsistent private-batch row into public evidence.
    sqlx::query("update candidates set visibility='public' where id=$1")
        .bind(f.candidate)
        .execute(&pool)
        .await?;
    let mut tx = worker_tx(&pool).await;
    assert!(
        record_with_intent(
            &mut tx,
            f.run,
            Some(CandidateInput::initial(f.candidate)),
            None,
            &f.attestation,
            &[],
            &[],
            trial_intent(&f)
        )
        .await
        .is_err()
    );
    tx.commit().await?;
    assert_no_trial_rows(&pool).await?;
    Ok(())
}

#[tokio::test]
async fn research_dependency_trial_records_only_owner_scoped_sealed_evidence() -> anyhow::Result<()>
{
    let Some(pool) = crate::db::testdb::pool().await else {
        return Ok(());
    };
    let f = private_trial_fixture(&pool).await?;
    let mut tx = worker_tx(&pool).await;
    assert!(crate::db::jobs::lock_running(&mut tx, f.job, "trial-worker", None).await?);
    let row = DeclarationRow {
        name: "solution".into(),
        kind: "theorem".into(),
        module: None,
        line: None,
        type_text: "True".into(),
        type_sha256: "d".repeat(64),
        statement_sha256: "e".repeat(64),
        value_sha256: None,
        axioms: vec![],
        docstring: None,
        uses: vec![],
        sorry_in_statement: false,
        sorry_in_proof: false,
        closure_sha256: None,
    };
    let recorded = record_with_intent(
        &mut tx,
        f.run,
        Some(CandidateInput::initial(f.candidate)),
        None,
        &f.attestation,
        &[row],
        &[],
        trial_intent(&f),
    )
    .await?;
    assert!(crate::db::jobs::complete(&mut *tx, f.job, "trial-worker").await?);
    tx.commit().await?;
    let (visibility, owner): (String, Option<Uuid>) =
        sqlx::query_as("select visibility,owner_id from verifications where id=$1")
            .bind(recorded.verification_id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(visibility, "private");
    assert_eq!(owner, Some(f.owner));
    let (run_visibility, run_owner): (String, Option<Uuid>) =
        sqlx::query_as("select visibility,owner_id from runs where id=$1")
            .bind(f.run)
            .fetch_one(&pool)
            .await?;
    assert_eq!(run_visibility, "private");
    assert_eq!(run_owner, Some(f.owner));
    let kernels: serde_json::Value =
        sqlx::query_scalar("select kernels from declarations where verification_id=$1")
            .bind(recorded.verification_id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(kernels, serde_json::json!({}));
    assert_eq!(check_log(&pool).await?.entries, 1);
    // The existing signer role can sign and append this exact private record's log head.
    use base64::{Engine, engine::general_purpose::STANDARD};
    let seed = [7u8; 32];
    let signer = crate::log::LogSigner::from_seed_base64(&STANDARD.encode(seed))?;
    let head = signer.sign_head(recorded.log_entry.seq, &recorded.log_entry.entry_sha256);
    let signer_db = crate::db::roles::as_role(&pool, "qed_signer_access").await;
    assert!(crate::db::log::insert_head(&signer_db, &head).await?);
    assert!(crate::log::verify_head(
        &ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key(),
        &head
    ));
    signer_db.close().await;
    let count: i64 = sqlx::query_scalar("select count(*) from theorems")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 0);
    let web = crate::db::roles::as_role(&pool, "qed_web_access").await;
    assert!(
        crate::db::lookup::proved(&web, crate::db::lookup::By::Statement, &"e".repeat(64), 10)
            .await?
            .is_empty()
    );
    let evidence = crate::db::verification_batches::evidence_for_attempt(
        &web,
        &f.token,
        f.batch,
        f.candidate,
        Some(recorded.verification_id),
    )
    .await?;
    assert_eq!(evidence.attestation, serde_json::to_value(&f.attestation)?);
    assert!(
        crate::db::verification_batches::evidence_for_attempt(
            &web,
            &f.other_token,
            f.batch,
            f.candidate,
            Some(recorded.verification_id)
        )
        .await
        .is_err()
    );
    web.close().await;
    Ok(())
}

#[tokio::test]
async fn private_base_capture_requires_independent_owner_intent() -> anyhow::Result<()> {
    let Some(pool) = crate::db::testdb::pool().await else {
        return Ok(());
    };
    let f = private_trial_fixture(&pool).await?;
    let mut a = f.attestation.clone();
    a.research_dependency = None;
    let mut step = a.steps[0].clone();
    step.idx = a.steps.len() as u32;
    step.name = crate::attestation::DEPENDENCY_BASE_CAPTURE_STEP.into();
    step.kind = crate::run::StepKind::Analyze;
    step.sandbox = "trusted".into();
    step.command = vec!["qed-verify".into(), "capture-dependency-base".into()];
    step.counts = true;
    step.verdict = crate::run::StepVerdict::Ok;
    step.exit_code = Some(0);
    step.outputs = std::collections::BTreeMap::from([
        ("bundle_sha256".into(), serde_json::json!("a".repeat(64))),
        (
            "check_report_sha256".into(),
            serde_json::json!("b".repeat(64)),
        ),
    ]);
    a.steps.push(step);
    let a = a.seal()?;
    assert!(RecordIntent::Ordinary.check_attestation(&a).is_err());
    for owner in [f.other_owner, f.owner] {
        let mut tx = worker_tx(&pool).await;
        assert!(crate::db::jobs::lock_running(&mut tx, f.job, "trial-worker", None).await?);
        let result = record_with_intent(
            &mut tx,
            f.run,
            Some(CandidateInput::initial(f.candidate)),
            None,
            &a,
            &[],
            &[],
            RecordIntent::PrivateBaseCapture {
                owner_id: owner,
                job_id: f.job,
            },
        )
        .await;
        if owner == f.other_owner {
            assert!(result.is_err());
            tx.rollback().await?;
            assert_no_trial_rows(&pool).await?;
        } else {
            let recorded = result?;
            tx.commit().await?;
            let (visibility, owner): (String, Option<Uuid>) =
                sqlx::query_as("select visibility,owner_id from verifications where id=$1")
                    .bind(recorded.verification_id)
                    .fetch_one(&pool)
                    .await?;
            assert_eq!((visibility, owner), ("private".into(), Some(f.owner)));
        }
    }
    Ok(())
}
