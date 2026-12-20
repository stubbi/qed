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
            items_per_hour: Some(10),
            in_flight: Some(10),
            bytes_per_hour: Some(100000),
            by: "test",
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
        assert!(jobs::lock_running(&mut tx, anchor.job, "capture-worker", None).await?);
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

fn trial_value(eligibility: Value) -> Value {
    let key = ed25519_dalek::SigningKey::from_bytes(&[31; 32]).verifying_key();
    json!({
        "eligibility":eligibility,"mode":"full",
        "base_verification":Uuid::new_v4().to_string(),
        "base_attestation_sha256":"d".repeat(64),
        "base_module_key":"e".repeat(64),
        "bundle_sha256":"f".repeat(64),
        "check_report_sha256":"0".repeat(64),
        "log_key_hex":hex::encode(key.as_bytes())
    })
}

#[test]
fn trial_config_requires_exact_nested_eligibility_mode_digests_and_pinned_public_key() {
    let eligibility = config_value(Uuid::new_v4(), Uuid::new_v4(), &"c".repeat(64));
    let raw = trial_value(eligibility);
    let trial = DependencyTrialConfig::parse(&raw.to_string()).unwrap();
    assert_eq!(trial.mode(), TrialMode::Full);
    assert_eq!(
        trial.base_verification().to_string(),
        raw["base_verification"]
    );
    assert_eq!(
        trial.base_attestation_sha256(),
        raw["base_attestation_sha256"]
    );
    assert_eq!(trial.base_module_key(), raw["base_module_key"]);
    assert_eq!(trial.bundle_sha256(), raw["bundle_sha256"]);
    assert_eq!(trial.check_report_sha256(), raw["check_report_sha256"]);
    assert_eq!(hex::encode(trial.log_key().as_bytes()), raw["log_key_hex"]);
    assert!(!format!("{trial:?}").contains(raw["base_verification"].as_str().unwrap()));
    let mut incremental = raw.clone();
    incremental["mode"] = json!("incremental");
    assert_eq!(
        DependencyTrialConfig::parse(&incremental.to_string())
            .unwrap()
            .mode(),
        TrialMode::Incremental
    );
    for (field, value) in [
        ("mode", json!("auto")),
        ("base_verification", json!(Uuid::nil().to_string())),
        ("base_attestation_sha256", json!("D".repeat(64))),
        ("base_module_key", json!("e".repeat(63))),
        ("bundle_sha256", json!("not-a-digest")),
        ("check_report_sha256", json!("0".repeat(65))),
        ("log_key_hex", json!("not-a-public-key")),
        ("log_key_hex", json!("0".repeat(64))),
        ("extra", json!(true)),
    ] {
        let mut bad = raw.clone();
        bad[field] = value;
        assert!(
            DependencyTrialConfig::parse(&bad.to_string()).is_err(),
            "{field}"
        );
    }
    let mut bad = raw.clone();
    bad["eligibility"]["environment"] = json!("other");
    assert!(DependencyTrialConfig::parse(&bad.to_string()).is_err());
    bad = raw.clone();
    bad.as_object_mut().unwrap().remove("base_module_key");
    assert!(DependencyTrialConfig::parse(&bad.to_string()).is_err());
}

#[test]
fn overlapping_base_and_trial_fingerprints_never_select_either() {
    let raw = config_value(Uuid::new_v4(), Uuid::new_v4(), &"c".repeat(64));
    let base = BaseCaptureConfig::parse(&raw.to_string()).unwrap();
    let mut trial_raw = trial_value(raw.clone());
    let trial = DependencyTrialConfig::parse(&trial_raw.to_string()).unwrap();
    let image = raw["verify_image"].as_str().unwrap();
    let fp = raw["pair_input_sha256"].as_str().unwrap();
    let choose =
        |b, t, fp| matching_selection(b, t, "kube", "v4.33.1-core", image, Some(image), fp);
    assert_eq!(choose(None, None, fp), Selection::None);
    assert_eq!(choose(Some(&base), None, fp), Selection::Base);
    assert_eq!(choose(None, Some(&trial), fp), Selection::Trial);
    assert_eq!(choose(Some(&base), Some(&trial), fp), Selection::Conflict);
    trial_raw["eligibility"]["pair_input_sha256"] = json!("1".repeat(64));
    let different = DependencyTrialConfig::parse(&trial_raw.to_string()).unwrap();
    assert_eq!(choose(Some(&base), Some(&different), fp), Selection::Base);
    let fp1 = "1".repeat(64);
    let fp2 = "2".repeat(64);
    assert_eq!(
        choose(Some(&base), Some(&different), &fp1),
        Selection::Trial
    );
    assert_eq!(choose(Some(&base), Some(&different), &fp2), Selection::None);
}

#[test]
fn bounded_trial_allowlist_selects_two_exact_distinct_pairs() {
    let eligibility = config_value(Uuid::new_v4(), Uuid::new_v4(), &"c".repeat(64));
    let full = trial_value(eligibility.clone());
    let mut incremental = full.clone();
    incremental["mode"] = json!("incremental");
    incremental["eligibility"]["pair_input_sha256"] = json!("1".repeat(64));
    let image = eligibility["verify_image"].as_str().unwrap();
    let full_fp = eligibility["pair_input_sha256"].as_str().unwrap();
    let incremental_fp = incremental["eligibility"]["pair_input_sha256"]
        .as_str()
        .unwrap();

    // The original single object and a one-entry array are identical selector inputs.
    for raw in [full.clone(), json!([full.clone()])] {
        let allowed = DependencyTrialAllowlist::parse(&raw.to_string()).unwrap();
        assert_eq!(
            allowed
                .matching("kube", "v4.33.1-core", image, Some(image), full_fp)
                .unwrap()
                .mode(),
            TrialMode::Full
        );
        assert!(
            allowed
                .matching("kube", "v4.33.1-core", image, Some(image), incremental_fp)
                .is_none()
        );
    }
    let allowed =
        DependencyTrialAllowlist::parse(&json!([full.clone(), incremental.clone()]).to_string())
            .unwrap();
    assert_eq!(
        allowed
            .matching("kube", "v4.33.1-core", image, Some(image), full_fp)
            .unwrap()
            .mode(),
        TrialMode::Full
    );
    assert_eq!(
        allowed
            .matching("kube", "v4.33.1-core", image, Some(image), incremental_fp)
            .unwrap()
            .mode(),
        TrialMode::Incremental
    );
    assert!(
        allowed
            .matching("local", "v4.33.1-core", image, Some(image), incremental_fp)
            .is_none()
    );
    let base = BaseCaptureConfig::parse(&eligibility.to_string()).unwrap();
    for (fp, want) in [
        (full_fp, Selection::Conflict),
        (incremental_fp, Selection::Trial),
    ] {
        let trial = allowed.matching("kube", "v4.33.1-core", image, Some(image), fp);
        assert_eq!(
            matching_selection(
                Some(&base),
                trial,
                "kube",
                "v4.33.1-core",
                image,
                Some(image),
                fp
            ),
            want
        );
    }
    // The matched crossover still uses two independent exact mode pins.
    let mut swapped_full = full.clone();
    swapped_full["mode"] = json!("incremental");
    let mut swapped_incremental = incremental.clone();
    swapped_incremental["mode"] = json!("full");
    let swapped =
        DependencyTrialAllowlist::parse(&json!([swapped_full, swapped_incremental]).to_string())
            .unwrap();
    assert_eq!(
        swapped
            .matching("kube", "v4.33.1-core", image, Some(image), full_fp)
            .unwrap()
            .mode(),
        TrialMode::Incremental
    );
    assert_eq!(
        swapped
            .matching("kube", "v4.33.1-core", image, Some(image), incremental_fp)
            .unwrap()
            .mode(),
        TrialMode::Full
    );
}

#[test]
fn trial_allowlist_refuses_duplicate_overlap_and_different_base_pins() {
    let eligibility = config_value(Uuid::new_v4(), Uuid::new_v4(), &"c".repeat(64));
    let a = trial_value(eligibility.clone());
    let mut b = a.clone();
    b["mode"] = json!("incremental");
    assert!(DependencyTrialAllowlist::parse(&json!([a.clone(), b.clone()]).to_string()).is_err());
    b["eligibility"]["pair_input_sha256"] = json!("1".repeat(64));
    assert!(DependencyTrialAllowlist::parse("[]").is_err());
    assert!(
        DependencyTrialAllowlist::parse(&json!([a.clone(), b.clone(), a.clone()]).to_string())
            .is_err()
    );
    for field in [
        "base_verification",
        "base_attestation_sha256",
        "base_module_key",
        "bundle_sha256",
        "check_report_sha256",
        "log_key_hex",
    ] {
        let mut different = b.clone();
        different[field] = match field {
            "base_verification" => json!(Uuid::new_v4().to_string()),
            "log_key_hex" => json!(hex::encode(
                ed25519_dalek::SigningKey::from_bytes(&[42; 32])
                    .verifying_key()
                    .as_bytes()
            )),
            _ => json!("2".repeat(64)),
        };
        assert!(
            DependencyTrialAllowlist::parse(&json!([a.clone(), different]).to_string()).is_err(),
            "{field}"
        );
    }
    for field in [
        "owner_anchor_candidate",
        "owner_anchor_verification",
        "owner_anchor_attestation",
        "verify_image",
    ] {
        let mut different = b.clone();
        different["eligibility"][field] = match field {
            "verify_image" => json!(format!(
                "ghcr.io/stubbi/qed-verify@sha256:{}",
                "2".repeat(64)
            )),
            "owner_anchor_attestation" => json!("2".repeat(64)),
            _ => json!(Uuid::new_v4().to_string()),
        };
        assert!(
            DependencyTrialAllowlist::parse(&json!([a.clone(), different]).to_string()).is_err(),
            "{field}"
        );
    }
}

#[test]
fn immutable_main_release_tag_preserves_exact_full_reference() {
    let mut raw = config_value(Uuid::new_v4(), Uuid::new_v4(), &"c".repeat(64));
    let digest = "a".repeat(64);
    let tagged = format!("ghcr.io/stubbi/qed-verify:main-20261208140100-84663aa@sha256:{digest}");
    let untagged = format!("ghcr.io/stubbi/qed-verify@sha256:{digest}");
    raw["verify_image"] = json!(tagged);
    let capture = BaseCaptureConfig::parse(&raw.to_string())
        .expect("canonical immutable GitOps release reference");
    let fp = raw["pair_input_sha256"].as_str().unwrap();
    assert!(capture.matches("kube", "v4.33.1-core", &tagged, Some(&tagged), fp));
    assert!(!capture.matches("kube", "v4.33.1-core", &untagged, Some(&tagged), fp));
    assert!(!capture.matches("kube", "v4.33.1-core", &tagged, Some(&untagged), fp));
    for invalid in [
        "ghcr.io/stubbi/qed-verify:main-20261208140100-84663aa".to_string(),
        format!("ghcr.io/stubbi/qed-verify:latest@sha256:{digest}"),
        format!("ghcr.io/stubbi/qed-verify:main-20261208140100-84663AA@sha256:{digest}"),
        format!("ghcr.io/stubbi/qed-verify:main-2026120814010-84663aa@sha256:{digest}"),
        format!("ghcr.io/stubbi/qed-verify:main-20269999140100-84663aa@sha256:{digest}"),
        format!("ghcr.io/stubbi/qed-verify:main-20261208140100-84663aaa@sha256:{digest}"),
        format!("ghcr.io/other/qed-verify:main-20261208140100-84663aa@sha256:{digest}"),
        format!("ghcr.io/stubbi/qed-worker:main-20261208140100-84663aa@sha256:{digest}"),
        format!("ghcr.io/stubbi/qed-verify:main-20261208140100-84663aa-extra@sha256:{digest}"),
        format!(
            "ghcr.io/stubbi/qed-verify:main-20261208140100-84663aa@sha256:{}",
            "A".repeat(64)
        ),
    ] {
        raw["verify_image"] = json!(invalid);
        assert!(
            BaseCaptureConfig::parse(&raw.to_string()).is_err(),
            "{invalid}"
        );
    }
    raw["verify_image"] = json!(untagged);
    assert!(BaseCaptureConfig::parse(&raw.to_string()).is_ok());
}

#[test]
fn tagged_release_trials_require_identical_full_image_pin() {
    let mut eligibility = config_value(Uuid::new_v4(), Uuid::new_v4(), &"c".repeat(64));
    let digest = "a".repeat(64);
    let image = format!("ghcr.io/stubbi/qed-verify:main-20261208140100-84663aa@sha256:{digest}");
    eligibility["verify_image"] = json!(image);
    let a = trial_value(eligibility.clone());
    let mut b = a.clone();
    b["mode"] = json!("incremental");
    b["eligibility"]["pair_input_sha256"] = json!("1".repeat(64));
    let allowed =
        DependencyTrialAllowlist::parse(&json!([a.clone(), b.clone()]).to_string()).unwrap();
    assert_eq!(
        allowed
            .matching(
                "kube",
                "v4.33.1-core",
                &image,
                Some(&image),
                &"1".repeat(64)
            )
            .unwrap()
            .mode(),
        TrialMode::Incremental
    );
    b["eligibility"]["verify_image"] = json!(format!(
        "ghcr.io/stubbi/qed-verify:main-20261208140101-84663aa@sha256:{digest}"
    ));
    assert!(DependencyTrialAllowlist::parse(&json!([a.clone(), b.clone()]).to_string()).is_err());
    b["eligibility"]["verify_image"] = json!(format!("ghcr.io/stubbi/qed-verify@sha256:{digest}"));
    assert!(DependencyTrialAllowlist::parse(&json!([a, b]).to_string()).is_err());
}
