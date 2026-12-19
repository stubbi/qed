use super::*;
use crate::attestation::tests::sample;
use crate::db::{log::insert_head, modules, record, registry::CandidateInput, runs, testdb};
use crate::log::{Entry, LogSigner};
use crate::module::KeyInputs;
use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::SigningKey;

struct Fixture {
    key: String,
    verification: Uuid,
    attestation: Attestation,
    entry: Entry,
    candidate: Uuid,
    owner: Option<Uuid>,
    batch: Option<Uuid>,
}

fn signer(seed: u8) -> (LogSigner, VerifyingKey) {
    let seed = [seed; 32];
    (
        LogSigner::from_seed_base64(&STANDARD.encode(seed)).unwrap(),
        SigningKey::from_bytes(&seed).verifying_key(),
    )
}

async fn fixture(pool: &PgPool, name: &str, private: bool) -> anyhow::Result<Fixture> {
    sqlx::query(
        "insert into sources (id,name,kind) values ('s','s','library') on conflict do nothing",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "insert into environments (id,toolchain) values ('test','test') on conflict do nothing",
    )
    .execute(pool)
    .await?;
    let owner: Option<Uuid> = if private {
        Some(sqlx::query_scalar("insert into identities (kind, handle, display_name) values ('agent',$1,$1) returning id")
            .bind(name).fetch_one(pool).await?)
    } else {
        None
    };
    let visibility = if private { "private" } else { "public" };
    let candidate: Uuid = sqlx::query_scalar("insert into candidates (source_id,external_id,kind,visibility,owner_id) values ('s',$1,'pair',$2,$3) returning id")
        .bind(name).bind(visibility).bind(owner).fetch_one(pool).await?;
    let job: Uuid =
        sqlx::query_scalar("insert into jobs (kind,state) values ('verify','done') returning id")
            .fetch_one(pool)
            .await?;
    let batch = if let Some(owner) = owner {
        sqlx::query("insert into verification_clients (owner_id,environments,items_per_hour,in_flight,bytes_per_hour,enabled) values ($1,array['test'],1,1,10000,true)")
            .bind(owner).execute(pool).await?;
        let batch: Uuid = sqlx::query_scalar("insert into verification_batches (owner_id,request_id,request_sha256,item_count,body_bytes) values ($1,$2,$3,1,10) returning id")
            .bind(owner).bind(Uuid::new_v4()).bind("a".repeat(64)).fetch_one(pool).await?;
        sqlx::query("insert into verification_batch_items (batch_id,ordinal,client_key,candidate_id,job_id) values ($1,0,'fixture',$2,$3)")
            .bind(batch).bind(candidate).bind(job).execute(pool).await?;
        Some(batch)
    } else {
        None
    };
    let run = Uuid::new_v4();
    runs::create_run(pool, run, Some(candidate), Some(job), "pair", "qed", "test").await?;
    let mut attestation = sample();
    attestation.environment.id = "test".into();
    attestation.run.run_id = run.to_string();
    let attestation = attestation.seal()?;
    let mut tx = pool.begin().await?;
    let recorded = record::record(
        &mut tx,
        run,
        Some(CandidateInput::initial(candidate)),
        None,
        &attestation,
        &[],
        &[],
    )
    .await?;
    let module = modules::NewModule {
        inputs: KeyInputs {
            environment: "test".into(),
            environment_image: String::new(),
            lean_sha256: "1".repeat(64),
            module: "Fixture.Proof".into(),
            source_sha256: "2".repeat(64),
            imports: vec![],
        },
        compiled_sha256: "3".repeat(64),
        compiled_bytes: 16,
        step: "build:challenge:Fixture.Proof".into(),
    };
    // The fixture deliberately does not establish module coverage from its sealed steps.
    // The adapter must not turn this locator into authority for reuse.
    let key = module.inputs.key();
    assert_eq!(
        modules::record(&mut tx, recorded.verification_id, "unchecked", &[module]).await?,
        1
    );
    tx.commit().await?;
    Ok(Fixture {
        key,
        verification: recorded.verification_id,
        attestation,
        entry: recorded.log_entry,
        candidate,
        owner,
        batch,
    })
}

impl Fixture {
    fn request(&self) -> EvidenceRequest<'_> {
        EvidenceRequest {
            module_key: &self.key,
            verification_id: self.verification,
            attestation_sha256: &self.attestation.attestation_sha256,
        }
    }
}

async fn read(
    pool: &PgPool,
    viewer: Option<Uuid>,
    f: &Fixture,
    key: &VerifyingKey,
) -> Result<Option<AuthorizedLogEvidence>, EvidenceError> {
    authorized_log_evidence(pool, viewer, &f.request(), key).await
}

#[tokio::test]
async fn private_scope_and_public_scope_use_exact_authorized_records() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let a = fixture(&pool, "a", true).await?;
    let b = fixture(&pool, "b", true).await?;
    let p = fixture(&pool, "public", false).await?;
    let (signer, key) = signer(1);
    insert_head(&pool, &signer.sign_head(p.entry.seq, &p.entry.entry_sha256)).await?;
    let result = read(&pool, a.owner, &a, &key).await?.expect("owned record");
    assert_eq!(result.verification_id(), a.verification);
    assert_eq!(result.module_key(), a.key);
    assert_eq!(result.scope(), EvidenceScope::Private(a.owner.unwrap()));
    assert_eq!(result.attestation(), &a.attestation);
    assert_eq!(
        result.inclusion().target().attestation_sha256,
        a.attestation.attestation_sha256
    );
    assert_eq!(
        result.suffix(),
        &[a.entry.clone(), b.entry.clone(), p.entry.clone()]
    );
    assert_eq!(result.inclusion().head().seq, p.entry.seq);
    let b_result = read(&pool, b.owner, &b, &key)
        .await?
        .expect("other owner reads own record");
    assert_eq!(b_result.attestation(), &b.attestation);
    assert_eq!(b_result.suffix(), &[b.entry.clone(), p.entry.clone()]);
    assert!(read(&pool, b.owner, &a, &key).await?.is_none());
    assert!(read(&pool, None, &a, &key).await?.is_none());
    for viewer in [None, a.owner, b.owner] {
        assert_eq!(
            read(&pool, viewer, &p, &key).await?.unwrap().scope(),
            EvidenceScope::Public
        );
    }
    let wrong_key = "5".repeat(64);
    let mut request = a.request();
    request.module_key = &wrong_key;
    assert!(
        authorized_log_evidence(&pool, a.owner, &request, &key)
            .await?
            .is_none()
    );
    let mut request = a.request();
    request.verification_id = Uuid::new_v4();
    assert!(
        authorized_log_evidence(&pool, a.owner, &request, &key)
            .await?
            .is_none()
    );
    let mut request = a.request();
    let wrong_digest = "4".repeat(64);
    request.attestation_sha256 = &wrong_digest;
    assert!(
        authorized_log_evidence(&pool, a.owner, &request, &key)
            .await?
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn nearest_covering_head_and_pinned_key_are_required() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let a = fixture(&pool, "a", true).await?;
    let b = fixture(&pool, "b", true).await?;
    let (signer1, key1) = signer(1);
    let (signer2, key2) = signer(2);
    assert!(matches!(
        read(&pool, a.owner, &a, &key1).await,
        Err(EvidenceError::Unsigned)
    ));
    insert_head(
        &pool,
        &signer1.sign_head(a.entry.seq, &a.entry.entry_sha256),
    )
    .await?;
    insert_head(
        &pool,
        &signer2.sign_head(b.entry.seq, &b.entry.entry_sha256),
    )
    .await?;
    assert!(matches!(
        read(&pool, a.owner, &a, &key2).await,
        Err(EvidenceError::Inclusion(_))
    ));
    let result = read(&pool, a.owner, &a, &key1)
        .await?
        .expect("nearest head");
    assert_eq!(result.inclusion().head().seq, a.entry.seq);
    assert_eq!(result.suffix(), std::slice::from_ref(&a.entry));
    Ok(())
}

#[tokio::test]
async fn stored_attestation_must_match_sealed_record() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let a = fixture(&pool, "a", true).await?;
    let (signer, key) = signer(1);
    insert_head(&pool, &signer.sign_head(a.entry.seq, &a.entry.entry_sha256)).await?;
    sqlx::query("update verifications set attestation = attestation || '{\"unexpected\":true}'::jsonb where id=$1")
        .bind(a.verification).execute(&pool).await?;
    assert!(matches!(
        read(&pool, a.owner, &a, &key).await,
        Err(EvidenceError::Attestation)
    ));
    // No distinction between missing and unauthorized, even when the stored evidence is invalid.
    assert!(read(&pool, None, &a, &key).await?.is_none());
    sqlx::query("update verifications set attestation = $2 where id=$1")
        .bind(a.verification)
        .bind(serde_json::to_value(&a.attestation)?)
        .execute(&pool)
        .await?;
    sqlx::query("update verifications set attestation = jsonb_set(attestation,'{run,operated_by}','\"witness\"') where id=$1")
        .bind(a.verification).execute(&pool).await?;
    assert!(matches!(
        read(&pool, a.owner, &a, &key).await,
        Err(EvidenceError::Attestation)
    ));
    Ok(())
}

#[tokio::test]
async fn authority_requires_consistent_ownership_and_finished_qed_run() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let a = fixture(&pool, "a", true).await?;
    let b = fixture(&pool, "b", true).await?;
    let (signer, key) = signer(1);
    insert_head(&pool, &signer.sign_head(b.entry.seq, &b.entry.entry_sha256)).await?;
    sqlx::query("update verification_batches set owner_id=$1 where id=$2")
        .bind(b.owner)
        .bind(a.batch)
        .execute(&pool)
        .await?;
    for viewer in [None, a.owner, b.owner] {
        assert!(read(&pool, viewer, &a, &key).await?.is_none());
    }
    sqlx::query("update verification_batches set owner_id=$1 where id=$2")
        .bind(a.owner)
        .bind(a.batch)
        .execute(&pool)
        .await?;
    sqlx::query("update candidates set visibility='public' where id=$1")
        .bind(a.candidate)
        .execute(&pool)
        .await?;
    assert!(read(&pool, a.owner, &a, &key).await?.is_none());
    assert!(read(&pool, None, &a, &key).await?.is_none());
    sqlx::query("update candidates set visibility='private' where id=$1")
        .bind(a.candidate)
        .execute(&pool)
        .await?;
    sqlx::query("update runs set runner='qed-second' where verification_id=$1")
        .bind(a.verification)
        .execute(&pool)
        .await?;
    assert!(read(&pool, a.owner, &a, &key).await?.is_none());
    sqlx::query("update runs set runner='qed',state='running' where verification_id=$1")
        .bind(a.verification)
        .execute(&pool)
        .await?;
    assert!(read(&pool, a.owner, &a, &key).await?.is_none());
    sqlx::query("update runs set state='finished',result='fail' where verification_id=$1")
        .bind(a.verification)
        .execute(&pool)
        .await?;
    assert!(read(&pool, a.owner, &a, &key).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn missing_log_or_gap_never_establish_inclusion() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let a = fixture(&pool, "a", true).await?;
    let b = fixture(&pool, "b", true).await?;
    let c = fixture(&pool, "c", true).await?;
    let (signer, key) = signer(1);
    insert_head(&pool, &signer.sign_head(c.entry.seq, &c.entry.entry_sha256)).await?;
    sqlx::query("delete from log_entries where seq=$1")
        .bind(b.entry.seq as i64)
        .execute(&pool)
        .await?;
    assert!(matches!(
        read(&pool, a.owner, &a, &key).await,
        Err(EvidenceError::Inclusion(_))
    ));
    assert!(matches!(
        read(&pool, b.owner, &b, &key).await,
        Err(EvidenceError::MissingEntry)
    ));
    Ok(())
}

#[tokio::test]
async fn sql_bounds_attestation_head_fields_and_suffix_range() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let a = fixture(&pool, "a", true).await?;
    let b = fixture(&pool, "b", true).await?;
    let (signer, key) = signer(1);
    let far = (a.entry.seq + MAX_INCLUSION_SUFFIX as u64) as i64;
    sqlx::query("update log_entries set seq=$1 where seq=$2")
        .bind(far)
        .bind(b.entry.seq as i64)
        .execute(&pool)
        .await?;
    insert_head(&pool, &signer.sign_head(far as u64, &b.entry.entry_sha256)).await?;
    assert!(matches!(
        read(&pool, a.owner, &a, &key).await,
        Err(EvidenceError::Bound)
    ));
    sqlx::query("delete from log_heads where seq=$1")
        .bind(far)
        .execute(&pool)
        .await?;
    insert_head(&pool, &signer.sign_head(a.entry.seq, &a.entry.entry_sha256)).await?;
    sqlx::query("update log_heads set signature=repeat('x',89) where seq=$1")
        .bind(a.entry.seq as i64)
        .execute(&pool)
        .await?;
    assert!(matches!(
        read(&pool, a.owner, &a, &key).await,
        Err(EvidenceError::Inclusion(_))
    ));
    sqlx::query("update verifications set attestation=jsonb_build_object('padding',repeat('x',$2)) where id=$1")
        .bind(a.verification).bind((MAX_ATTESTATION_BYTES+1) as i32).execute(&pool).await?;
    assert!(matches!(
        read(&pool, a.owner, &a, &key).await,
        Err(EvidenceError::Bound)
    ));
    Ok(())
}

#[tokio::test]
async fn both_existing_reader_roles_use_the_same_scoped_read() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let a = fixture(&pool, "owner", true).await?;
    let p = fixture(&pool, "public", false).await?;
    let (signer, key) = signer(1);
    insert_head(&pool, &signer.sign_head(p.entry.seq, &p.entry.entry_sha256)).await?;
    for role in ["qed_web_access", "qed_worker_access"] {
        let reader = crate::db::roles::as_role(&pool, role).await;
        assert!(read(&reader, a.owner, &a, &key).await?.is_some());
        assert!(read(&reader, None, &a, &key).await?.is_none());
        assert!(
            read(&reader, Some(Uuid::new_v4()), &a, &key)
                .await?
                .is_none()
        );
        assert!(read(&reader, None, &p, &key).await?.is_some());
        reader.close().await;
    }
    Ok(())
}

// A private batch does not become an independently public record merely because the fixture's
// stored visibility fields become inconsistent. Such a row is not eligible for this adapter.
#[tokio::test]
async fn a_batch_never_inherits_public_read_authority() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let a = fixture(&pool, "private-batch", true).await?;
    let (signer, key) = signer(1);
    insert_head(&pool, &signer.sign_head(a.entry.seq, &a.entry.entry_sha256)).await?;
    // These are disposable test rows; no production writer can update a sealed verification
    // or immutable module record.
    sqlx::query("update candidates set visibility='public' where id=$1")
        .bind(a.candidate)
        .execute(&pool)
        .await?;
    sqlx::query("update runs set visibility='public' where verification_id=$1")
        .bind(a.verification)
        .execute(&pool)
        .await?;
    sqlx::query("update verifications set visibility='public' where id=$1")
        .bind(a.verification)
        .execute(&pool)
        .await?;
    sqlx::query(
        "update module_records set visibility='public', owner_id=null where verification_id=$1",
    )
    .bind(a.verification)
    .execute(&pool)
    .await?;
    assert!(read(&pool, None, &a, &key).await?.is_none());
    assert!(read(&pool, a.owner, &a, &key).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn a_batch_job_with_a_different_candidate_is_not_independently_public() -> anyhow::Result<()>
{
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let a = fixture(&pool, "private-batch", true).await?;
    let p = fixture(&pool, "public-candidate", false).await?;
    let (signer, key) = signer(1);
    insert_head(&pool, &signer.sign_head(p.entry.seq, &p.entry.entry_sha256)).await?;
    assert!(read(&pool, None, &p, &key).await?.is_some());
    // A disposable inconsistent relationship: candidate and job are separate foreign keys.
    sqlx::query("update runs set job_id=(select job_id from verification_batch_items where candidate_id=$2) where verification_id=$1")
        .bind(p.verification).bind(a.candidate).execute(&pool).await?;
    for viewer in [None, a.owner] {
        assert!(read(&pool, viewer, &p, &key).await?.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn the_sealed_subject_kind_must_match_the_run_kind() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let a = fixture(&pool, "subject-kind", true).await?;
    let (signer, key) = signer(1);
    insert_head(&pool, &signer.sign_head(a.entry.seq, &a.entry.entry_sha256)).await?;
    assert!(read(&pool, a.owner, &a, &key).await?.is_some());
    // The signed subject remains a pair; both disposable relational fields now disagree.
    sqlx::query("update verifications set kind='project' where id=$1")
        .bind(a.verification)
        .execute(&pool)
        .await?;
    sqlx::query("update runs set kind='project' where verification_id=$1")
        .bind(a.verification)
        .execute(&pool)
        .await?;
    assert!(matches!(
        read(&pool, a.owner, &a, &key).await,
        Err(EvidenceError::Attestation)
    ));
    Ok(())
}

mod public_project;
