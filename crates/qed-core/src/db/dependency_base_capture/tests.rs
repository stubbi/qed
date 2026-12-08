use super::*;
use crate::db::{jobs, record, registry, runs, testdb, verification_batches as batches};
use serde_json::{Value, json};

fn config_value(candidate: Uuid, verification: Uuid, digest: &str) -> Value {
    json!({
        "owner_anchor_candidate":candidate.to_string(),
        "owner_anchor_verification":verification.to_string(),
        "owner_anchor_attestation":digest,
        "environment":"v4.33.1-core",
        "verify_image":format!("ghcr.io/stubbi/qed-verify@sha256:{}", "a".repeat(64)),
        "pair_input_sha256":"b".repeat(64)
    })
}

#[test]
fn strict_config_is_exact_and_debug_redacts_private_anchor() {
    let candidate = Uuid::new_v4();
    let verification = Uuid::new_v4();
    let mut raw = config_value(candidate, verification, &"c".repeat(64));
    let config = BaseCaptureConfig::parse(&raw.to_string()).unwrap();
    let image = raw["verify_image"].as_str().unwrap();
    let fingerprint = raw["pair_input_sha256"].as_str().unwrap();
    assert!(config.matches("kube", "v4.33.1-core", image, Some(image), fingerprint));
    for (executor, env, configured, descriptor, fp) in [
        ("local", "v4.33.1-core", image, Some(image), fingerprint),
        ("kube", "other-env", image, Some(image), fingerprint),
        ("kube", "v4.33.1-core", "wrong", Some(image), fingerprint),
        ("kube", "v4.33.1-core", image, None, fingerprint),
        ("kube", "v4.33.1-core", image, Some("wrong"), fingerprint),
        ("kube", "v4.33.1-core", image, Some(image), "wrong"),
    ] {
        assert!(!config.matches(executor, env, configured, descriptor, fp));
    }
    let debug = format!("{config:?}");
    assert!(!debug.contains(&candidate.to_string()));
    assert!(!debug.contains(&verification.to_string()));
    assert!(!debug.contains(&"c".repeat(64)));
    for (field, value) in [
        ("owner_anchor_candidate", json!("not-a-uuid")),
        ("owner_anchor_verification", json!(Uuid::nil().to_string())),
        ("owner_anchor_attestation", json!("C".repeat(64))),
        ("environment", json!("v4.36.0-core")),
        ("verify_image", json!("ghcr.io/stubbi/qed-verify:latest")),
        ("pair_input_sha256", json!("a".repeat(63))),
        ("unknown", json!(true)),
    ] {
        let mut bad = raw.clone();
        bad[field] = value;
        assert!(BaseCaptureConfig::parse(&bad.to_string()).is_err());
    }
    let duplicate = format!(
        r#"{{"environment":"v4.33.1-core",{}"#,
        &raw.to_string()[1..]
    );
    assert!(BaseCaptureConfig::parse(&duplicate).is_err());
    let mut noncanonical = raw.clone();
    noncanonical["owner_anchor_candidate"] = json!(candidate.simple().to_string());
    assert!(BaseCaptureConfig::parse(&noncanonical.to_string()).is_err());
    raw.as_object_mut()
        .unwrap()
        .remove("owner_anchor_attestation");
    assert!(BaseCaptureConfig::parse(&raw.to_string()).is_err());
    assert!(BaseCaptureConfig::parse("null").is_err());
    assert!(BaseCaptureConfig::parse("off").is_err());
}

async fn client(pool: &PgPool, name: &str, seed: &str) -> anyhow::Result<(Uuid, String)> {
    let owner: Uuid = sqlx::query_scalar(
        "insert into identities(kind,handle,display_name) values('agent',$1,$1) returning id",
    )
    .bind(name)
    .fetch_one(pool)
    .await?;
    let token = format!("qedv_{}", seed.repeat(64));
    batches::issue(
        pool,
        batches::Grant {
            owner,
            environments: &["v4.33.1-core".into()],
            items_per_hour: 10,
            in_flight: 10,
            bytes_per_hour: 100000,
        },
        &crate::sha256_hex(token.as_bytes()),
    )
    .await?;
    Ok((owner, token))
}

struct Attempt {
    input: CandidateInput,
    job: Uuid,
    run: Uuid,
    spec: Value,
}

async fn attempt(pool: &PgPool, token: &str) -> anyhow::Result<Attempt> {
    let req = serde_json::from_value(
        json!({"schema":"qed.verification-batch/v1","request_id":Uuid::new_v4().to_string(),"items":[{"key":"capture","environment":"v4.33.1-core","input":{"kind":"pair","challenge":[{"module":"Pilot","path":"Pilot.lean","text":"theorem t : True := True.intro"}],"solution":{"path":"Proof.lean","text":"import Pilot\ntheorem solution : True := True.intro"},"comparison":{"kind":"statement","module":"Pilot","target":"t","result":"solution","polarity":"proof"}}}]}),
    )?;
    let batch = batches::submit(pool, token, &req).await?.0;
    let candidate = batches::status(pool, token, batch).await?.items[0].id;
    let job = jobs::claim(
        pool,
        "capture-worker",
        &["verify".into()],
        &["M".into()],
        300,
    )
    .await?
    .expect("queued private batch")
    .id;
    let input = CandidateInput::initial(candidate);
    assert!(
        registry::begin_run(pool, input, "v4.33.1-core")
            .await?
            .is_some()
    );
    let run = Uuid::new_v4();
    runs::create_run(
        pool,
        run,
        Some(candidate),
        Some(job),
        "pair",
        "qed",
        "v4.33.1-core",
    )
    .await?;
    let spec = registry::candidate(pool, candidate).await?.payload["spec"].clone();
    Ok(Attempt {
        input,
        job,
        run,
        spec,
    })
}

struct Fixture {
    owner: Uuid,
    other: Uuid,
    other_token: String,
    anchor: Attempt,
    current: Attempt,
    config: BaseCaptureConfig,
}

impl Fixture {
    async fn make(pool: &PgPool) -> anyhow::Result<Self> {
        sqlx::query("insert into environments(id,toolchain) values('v4.33.1-core','test')")
            .execute(pool)
            .await?;
        let (owner, token) = client(pool, "owner", "a").await?;
        let (other, other_token) = client(pool, "other", "b").await?;
        let anchor = attempt(pool, &token).await?;
        let mut a = crate::attestation::tests::sample();
        a.environment.id = "v4.33.1-core".into();
        a.run.run_id = anchor.run.to_string();
        let crate::attestation::Subject::Pair(pair) = &mut a.subject else {
            unreachable!()
        };
        pair.source = "verification-requests".into();
        pair.external_id = anchor.input.id.to_string();
        let a = a.seal()?;
        let mut tx = pool.begin().await?;
        assert!(jobs::lock_running(&mut tx, anchor.job, "capture-worker").await?);
        let recorded =
            record::record(&mut tx, anchor.run, Some(anchor.input), None, &a, &[], &[]).await?;
        assert!(jobs::complete(&mut *tx, anchor.job, "capture-worker").await?);
        tx.commit().await?;
        let config = BaseCaptureConfig::parse(
            &config_value(
                anchor.input.id,
                recorded.verification_id,
                &a.attestation_sha256,
            )
            .to_string(),
        )?;
        let current = attempt(pool, &token).await?;
        Ok(Self {
            owner,
            other,
            other_token,
            anchor,
            current,
            config,
        })
    }
    async fn read(&self, pool: &PgPool) -> anyhow::Result<Option<Uuid>> {
        resolve_owner(
            pool,
            &self.config,
            self.current.input,
            self.current.job,
            self.current.run,
            "capture-worker",
            &self.current.spec,
        )
        .await
    }
}

#[tokio::test]
async fn anchor_and_new_batch_must_have_the_exact_same_private_owner() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let f = Fixture::make(&pool).await?;
    assert_eq!(f.read(&pool).await?, Some(f.owner));
    let worker = crate::db::roles::as_role(&pool, "qed_worker_access").await;
    assert_eq!(f.read(&worker).await?, Some(f.owner));
    worker.close().await;
    let other = attempt(&pool, &f.other_token).await?;
    assert_eq!(
        resolve_owner(
            &pool,
            &f.config,
            other.input,
            other.job,
            other.run,
            "capture-worker",
            &other.spec
        )
        .await?,
        None
    );
    assert_ne!(f.owner, f.other);
    let mut config = f.config.clone();
    config.owner_anchor_attestation = "f".repeat(64);
    assert_eq!(
        resolve_owner(
            &pool,
            &config,
            f.current.input,
            f.current.job,
            f.current.run,
            "capture-worker",
            &f.current.spec
        )
        .await?,
        None
    );
    config = f.config.clone();
    config.owner_anchor_candidate = other.input.id;
    assert_eq!(
        resolve_owner(
            &pool,
            &config,
            f.current.input,
            f.current.job,
            f.current.run,
            "capture-worker",
            &f.current.spec
        )
        .await?,
        None
    );
    Ok(())
}

#[tokio::test]
async fn candidate_job_generation_lease_and_exact_input_must_still_match() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let f = Fixture::make(&pool).await?;
    assert_eq!(f.read(&pool).await?, Some(f.owner));
    assert_eq!(
        resolve_owner(
            &pool,
            &f.config,
            CandidateInput {
                id: f.current.input.id,
                generation: 1
            },
            f.current.job,
            f.current.run,
            "capture-worker",
            &f.current.spec
        )
        .await?,
        None
    );
    assert_eq!(
        resolve_owner(
            &pool,
            &f.config,
            f.current.input,
            f.anchor.job,
            f.current.run,
            "capture-worker",
            &f.current.spec
        )
        .await?,
        None
    );
    assert_eq!(
        resolve_owner(
            &pool,
            &f.config,
            f.current.input,
            f.current.job,
            f.anchor.run,
            "capture-worker",
            &f.current.spec
        )
        .await?,
        None
    );
    assert_eq!(
        resolve_owner(
            &pool,
            &f.config,
            f.current.input,
            f.current.job,
            f.current.run,
            "other-worker",
            &f.current.spec
        )
        .await?,
        None
    );
    let mut spec = f.current.spec.clone();
    spec["solution"]["text"] = json!("different fixture source");
    assert_eq!(
        resolve_owner(
            &pool,
            &f.config,
            f.current.input,
            f.current.job,
            f.current.run,
            "capture-worker",
            &spec
        )
        .await?,
        None
    );
    sqlx::query("update jobs set lease_expires_at=now()-interval '1 second' where id=$1")
        .bind(f.current.job)
        .execute(&pool)
        .await?;
    assert_eq!(f.read(&pool).await?, None);
    Ok(())
}

#[tokio::test]
async fn disabled_or_wrong_environment_client_and_nonprivate_anchor_are_ineligible()
-> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let f = Fixture::make(&pool).await?;
    sqlx::query("update verification_clients set enabled=false where owner_id=$1")
        .bind(f.owner)
        .execute(&pool)
        .await?;
    assert_eq!(f.read(&pool).await?, None);
    sqlx::query("update verification_clients set enabled=true,environments=array['other'] where owner_id=$1").bind(f.owner).execute(&pool).await?;
    assert_eq!(f.read(&pool).await?, None);
    sqlx::query(
        "update verification_clients set environments=array['v4.33.1-core'] where owner_id=$1",
    )
    .bind(f.owner)
    .execute(&pool)
    .await?;
    assert_eq!(f.read(&pool).await?, Some(f.owner));
    sqlx::query("update candidates set visibility='public' where id=$1")
        .bind(f.anchor.input.id)
        .execute(&pool)
        .await?;
    assert_eq!(f.read(&pool).await?, None);
    sqlx::query("update candidates set visibility='private' where id=$1")
        .bind(f.anchor.input.id)
        .execute(&pool)
        .await?;
    // The anchor's sealed evidence must still be exact.
    sqlx::query("update verifications set attestation=attestation||'{\"unexpected\":true}'::jsonb where id=$1").bind(f.config.owner_anchor_verification).execute(&pool).await?;
    assert!(f.read(&pool).await.is_err());
    Ok(())
}

#[tokio::test]
async fn no_selection_after_dispatch_or_visibility_change() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let f = Fixture::make(&pool).await?;
    sqlx::query("update candidates set visibility='public' where id=$1")
        .bind(f.current.input.id)
        .execute(&pool)
        .await?;
    assert_eq!(f.read(&pool).await?, None);
    sqlx::query("update candidates set visibility='private' where id=$1")
        .bind(f.current.input.id)
        .execute(&pool)
        .await?;
    assert_eq!(f.read(&pool).await?, Some(f.owner));
    crate::db::runs::step_started(
        &pool,
        f.current.run,
        0,
        "fetch",
        crate::run::StepKind::Fetch,
        &[],
    )
    .await?;
    assert_eq!(f.read(&pool).await?, None);
    Ok(())
}

#[tokio::test]
async fn anchor_result_runner_and_batch_link_are_all_required() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let f = Fixture::make(&pool).await?;
    assert_eq!(f.read(&pool).await?, Some(f.owner));
    for (sql, restore) in [
        (
            "update verifications set result='fail' where id=$1",
            "update verifications set result='pass' where id=$1",
        ),
        (
            "update verifications set runner='qed-second' where id=$1",
            "update verifications set runner='qed' where id=$1",
        ),
        (
            "update verifications set visibility='public' where id=$1",
            "update verifications set visibility='private' where id=$1",
        ),
    ] {
        sqlx::query(sql)
            .bind(f.config.owner_anchor_verification)
            .execute(&pool)
            .await?;
        assert_eq!(f.read(&pool).await?, None);
        sqlx::query(restore)
            .bind(f.config.owner_anchor_verification)
            .execute(&pool)
            .await?;
        assert_eq!(f.read(&pool).await?, Some(f.owner));
    }
    sqlx::query("update verification_batches set owner_id=$2 where id=(select batch_id from verification_batch_items where candidate_id=$1)")
        .bind(f.anchor.input.id).bind(f.other).execute(&pool).await?;
    assert_eq!(f.read(&pool).await?, None);
    Ok(())
}
