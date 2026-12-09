use super::*;
use crate::attestation::ProjectSubject;
use crate::db::registry;
use crate::project::ProjectClaim;
use crate::run::StepKind;

struct ProjectFixture {
    verification: Uuid,
    candidate: Uuid,
    project: Uuid,
    job: Uuid,
    attestation: Attestation,
    entry: Entry,
}

impl ProjectFixture {
    fn request(&self) -> PublicProjectEvidenceRequest<'_> {
        PublicProjectEvidenceRequest {
            verification_id: self.verification,
            attestation_sha256: &self.attestation.attestation_sha256,
        }
    }
}

async fn project_fixture(
    pool: &PgPool,
    name: &str,
    path: Option<&str>,
) -> anyhow::Result<ProjectFixture> {
    project_fixture_with(pool, name, path, |_| {}).await
}

async fn project_fixture_with(
    pool: &PgPool,
    name: &str,
    path: Option<&str>,
    change: impl FnOnce(&mut Attestation),
) -> anyhow::Result<ProjectFixture> {
    project_fixture_with_release(pool, name, path, None, change).await
}

async fn project_fixture_with_release(
    pool: &PgPool,
    name: &str,
    path: Option<&str>,
    release: Option<&str>,
    change: impl FnOnce(&mut Attestation),
) -> anyhow::Result<ProjectFixture> {
    project_fixture_for_candidate(pool, name, name, path, release, change).await
}

async fn project_fixture_for_candidate(
    pool: &PgPool,
    name: &str,
    external_id: &str,
    path: Option<&str>,
    release: Option<&str>,
    change: impl FnOnce(&mut Attestation),
) -> anyhow::Result<ProjectFixture> {
    let mut attestation = sample();
    if let Some(release) = release {
        attestation.environment.toolchain = release.into();
    }
    let repo = format!("https://github.com/example/{name}");
    let toolchain = attestation.environment.toolchain.clone();
    attestation.environment.id = "test-public".into();
    attestation.subject = Subject::Project(ProjectSubject {
        source: "s".into(),
        external_id: external_id.into(),
        repo: repo.clone(),
        commit: "a".repeat(40),
        path: path.map(str::to_owned),
        comparators: Default::default(),
        toolchain_file: toolchain.clone(),
        manifest_sha256: "f".repeat(64),
    });
    sqlx::query(
        "insert into sources(id,name,kind) values ('s','s','library') on conflict do nothing",
    )
    .execute(pool)
    .await?;
    sqlx::query("insert into environments(id,toolchain,packages) values ('test-public',$1,$2) on conflict do nothing")
        .bind(&toolchain).bind(serde_json::to_value(&attestation.environment.packages)?).execute(pool).await?;
    let mut conn = pool.acquire().await?;
    let project =
        registry::ensure_project(&mut conn, "s", &ProjectClaim::repository_at(&repo, path)?)
            .await?;
    drop(conn);
    let candidate: Uuid = sqlx::query_scalar("insert into candidates(source_id,external_id,kind,project_id,visibility) values('s',$1,'build',$2,'public') returning id")
        .bind(external_id).bind(project).fetch_one(pool).await?;
    let job: Uuid =
        sqlx::query_scalar("insert into jobs(kind,state) values('verify','done') returning id")
            .fetch_one(pool)
            .await?;
    let run = Uuid::new_v4();
    runs::create_run(
        pool,
        run,
        Some(candidate),
        Some(job),
        "project",
        "qed",
        "test-public",
    )
    .await?;
    attestation.run.run_id = run.to_string();
    attestation.claim.polarity = None;
    // Benign fixture of the actual verifier's sealed fetch output schema. No
    // claim is made that these fixture steps establish complete replay coverage.
    let mut fetch = attestation.steps[0].clone();
    fetch.name = "fetch:source".into();
    fetch.kind = StepKind::Fetch;
    fetch
        .outputs
        .insert("commit".into(), serde_json::json!("a".repeat(40)));
    fetch
        .outputs
        .insert("lean_toolchain".into(), serde_json::json!(toolchain));
    fetch
        .outputs
        .insert("manifest_sha256".into(), serde_json::json!("f".repeat(64)));
    if let Some(path) = path {
        fetch.outputs.insert("path".into(), serde_json::json!(path));
    }
    attestation.steps[0].idx = 1;
    attestation.steps.insert(0, fetch);
    change(&mut attestation);
    let attestation = attestation.seal()?;
    let mut tx = pool.begin().await?;
    let record = record::record(
        &mut tx,
        run,
        Some(CandidateInput::initial(candidate)),
        Some(project),
        &attestation,
        &[],
        &[],
    )
    .await?;
    tx.commit().await?;
    Ok(ProjectFixture {
        verification: record.verification_id,
        candidate,
        project,
        job,
        attestation,
        entry: record.log_entry,
    })
}

async fn read_project(
    pool: &PgPool,
    f: &ProjectFixture,
    key: &VerifyingKey,
) -> Result<Option<PublicProjectLogEvidence>, EvidenceError> {
    public_project_log_evidence(pool, &f.request(), key).await
}

#[tokio::test]
async fn repository_project_uses_exact_signed_run_without_a_v1_module_locator() -> anyhow::Result<()>
{
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let root = project_fixture(&pool, "root", None).await?;
    let nested = project_fixture(&pool, "nested", Some("Lean/Project")).await?;
    let (signer, key) = signer(1);
    insert_head(
        &pool,
        &signer.sign_head(nested.entry.seq, &nested.entry.entry_sha256),
    )
    .await?;
    let count: i64 = sqlx::query_scalar("select count(*) from module_records")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 0);
    for role in ["qed_worker_access", "qed_web_access"] {
        let reader = crate::db::roles::as_role(&pool, role).await;
        let found = read_project(&reader, &root, &key)
            .await?
            .expect("exact public project");
        assert_eq!(found.verification_id(), root.verification);
        assert_eq!(found.attestation(), &root.attestation);
        assert_eq!(found.suffix(), &[root.entry.clone(), nested.entry.clone()]);
        assert_eq!(
            found.inclusion().target().attestation_sha256,
            root.attestation.attestation_sha256
        );
        assert_eq!(
            read_project(&reader, &nested, &key)
                .await?
                .unwrap()
                .attestation(),
            &nested.attestation
        );
        let mut request = root.request();
        request.verification_id = nested.verification;
        assert!(
            public_project_log_evidence(&reader, &request, &key)
                .await?
                .is_none()
        );
        request.verification_id = root.verification;
        request.attestation_sha256 = &nested.attestation.attestation_sha256;
        assert!(
            public_project_log_evidence(&reader, &request, &key)
                .await?
                .is_none()
        );
        request.attestation_sha256 = "invalid digest";
        assert!(
            public_project_log_evidence(&reader, &request, &key)
                .await?
                .is_none()
        );
        reader.close().await;
    }
    Ok(())
}

#[tokio::test]
async fn every_public_visibility_and_project_binding_is_required() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let f = project_fixture(&pool, "public", None).await?;
    let other = project_fixture(&pool, "other", None).await?;
    let (signer, key) = signer(1);
    insert_head(
        &pool,
        &signer.sign_head(other.entry.seq, &other.entry.entry_sha256),
    )
    .await?;
    assert!(read_project(&pool, &f, &key).await?.is_some());
    let owner: Uuid = sqlx::query_scalar("insert into identities(kind,handle,display_name) values ('agent','public-owner','public-owner') returning id").fetch_one(&pool).await?;
    for (table, id) in [("candidates", f.candidate), ("projects", f.project)] {
        sqlx::query(&format!("update {table} set owner_id=$2 where id=$1"))
            .bind(id)
            .bind(owner)
            .execute(&pool)
            .await?;
        assert!(
            read_project(&pool, &f, &key).await?.is_none(),
            "{table} owner"
        );
        let visible: bool = sqlx::query_scalar(
            "select exists(select 1 from registry_package_public_runs where verification_id=$1)",
        )
        .bind(f.verification)
        .fetch_one(&pool)
        .await?;
        assert!(!visible, "{table} owner in registry view");
        sqlx::query(&format!("update {table} set owner_id=null where id=$1"))
            .bind(id)
            .execute(&pool)
            .await?;
    }
    for (table, where_sql, id) in [
        ("candidates", "id=$1", f.candidate),
        ("projects", "id=$1", f.project),
        (
            "builds",
            "id=(select build_id from verifications where id=$1)",
            f.verification,
        ),
        ("runs", "verification_id=$1", f.verification),
        ("verifications", "id=$1", f.verification),
    ] {
        sqlx::query(&format!(
            "update {table} set visibility='private' where {where_sql}"
        ))
        .bind(id)
        .execute(&pool)
        .await?;
        assert!(read_project(&pool, &f, &key).await?.is_none(), "{table}");
        sqlx::query(&format!(
            "update {table} set visibility='public' where {where_sql}"
        ))
        .bind(id)
        .execute(&pool)
        .await?;
    }
    sqlx::query("update candidates set project_id=$2 where id=$1")
        .bind(f.candidate)
        .bind(other.project)
        .execute(&pool)
        .await?;
    assert!(read_project(&pool, &f, &key).await?.is_none());
    sqlx::query("update candidates set project_id=$2 where id=$1")
        .bind(f.candidate)
        .bind(f.project)
        .execute(&pool)
        .await?;
    sqlx::query("update runs set runner='qed-second' where verification_id=$1")
        .bind(f.verification)
        .execute(&pool)
        .await?;
    assert!(read_project(&pool, &f, &key).await?.is_none());
    sqlx::query("update runs set runner='qed',state='running' where verification_id=$1")
        .bind(f.verification)
        .execute(&pool)
        .await?;
    assert!(read_project(&pool, &f, &key).await?.is_none());
    sqlx::query("update runs set state='finished',result='fail' where verification_id=$1")
        .bind(f.verification)
        .execute(&pool)
        .await?;
    assert!(read_project(&pool, &f, &key).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn both_private_batch_links_and_research_records_are_ineligible() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let batch = fixture(&pool, "private-batch", true).await?;
    let f = project_fixture(&pool, "public", None).await?;
    let (signer, key) = signer(1);
    insert_head(&pool, &signer.sign_head(f.entry.seq, &f.entry.entry_sha256)).await?;
    assert!(read_project(&pool, &f, &key).await?.is_some());
    let private_job: Uuid =
        sqlx::query_scalar("select job_id from verification_batch_items where candidate_id=$1")
            .bind(batch.candidate)
            .fetch_one(&pool)
            .await?;
    // Disposable relational rows, independently bind both sides of the batch relation.
    sqlx::query("update verification_batch_items set candidate_id=$1 where batch_id=$2")
        .bind(f.candidate)
        .bind(batch.batch)
        .execute(&pool)
        .await?;
    assert!(read_project(&pool, &f, &key).await?.is_none());
    sqlx::query("update verification_batch_items set candidate_id=$1,job_id=$2 where batch_id=$3")
        .bind(batch.candidate)
        .bind(f.job)
        .bind(batch.batch)
        .execute(&pool)
        .await?;
    assert!(read_project(&pool, &f, &key).await?.is_none());
    sqlx::query("update verification_batch_items set job_id=$1 where batch_id=$2")
        .bind(private_job)
        .bind(batch.batch)
        .execute(&pool)
        .await?;
    assert!(read_project(&pool, &f, &key).await?.is_some());
    sqlx::query("update verifications set attestation=attestation || '{\"research_dependency\":{}}'::jsonb where id=$1").bind(f.verification).execute(&pool).await?;
    assert!(read_project(&pool, &f, &key).await?.is_none());
    let pair = PublicProjectEvidenceRequest {
        verification_id: batch.verification,
        attestation_sha256: &batch.attestation.attestation_sha256,
    };
    assert!(
        public_project_log_evidence(&pool, &pair, &key)
            .await?
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn sealed_repository_source_and_environment_must_match_the_exact_database_record()
-> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let f = project_fixture(&pool, "nested", Some("Lean/Project")).await?;
    let (signer, key) = signer(1);
    insert_head(&pool, &signer.sign_head(f.entry.seq, &f.entry.entry_sha256)).await?;
    assert!(read_project(&pool, &f, &key).await?.is_some());
    for (change, restore, id) in [
        (
            "update projects set repo_key='github.com/example/nested' where id=$1",
            "update projects set repo_key='github.com/example/nested//Lean/Project' where id=$1",
            f.project,
        ),
        (
            "update projects set repo_url='https://github.com/example/another' where id=$1",
            "update projects set repo_url='https://github.com/example/nested' where id=$1",
            f.project,
        ),
        (
            "update builds set commit=repeat('b',40) where id=(select build_id from verifications where id=$1)",
            "update builds set commit=repeat('a',40) where id=(select build_id from verifications where id=$1)",
            f.verification,
        ),
        (
            "update builds set manifest_sha256=repeat('b',64) where id=(select build_id from verifications where id=$1)",
            "update builds set manifest_sha256=repeat('f',64) where id=(select build_id from verifications where id=$1)",
            f.verification,
        ),
        (
            "update candidates set external_id='another' where id=$1",
            "update candidates set external_id='nested' where id=$1",
            f.candidate,
        ),
    ] {
        sqlx::query(change).bind(id).execute(&pool).await?;
        assert!(
            matches!(
                read_project(&pool, &f, &key).await,
                Err(EvidenceError::Attestation)
            ),
            "{change}"
        );
        sqlx::query(restore).bind(id).execute(&pool).await?;
    }
    sqlx::query(
        "insert into sources(id,name,kind) values ('other-source','other-source','library')",
    )
    .execute(&pool)
    .await?;
    sqlx::query("update candidates set source_id='other-source' where id=$1")
        .bind(f.candidate)
        .execute(&pool)
        .await?;
    assert!(matches!(
        read_project(&pool, &f, &key).await,
        Err(EvidenceError::Attestation)
    ));
    sqlx::query("update candidates set source_id='s' where id=$1")
        .bind(f.candidate)
        .execute(&pool)
        .await?;
    sqlx::query("update environments set toolchain='another' where id='test-public'")
        .execute(&pool)
        .await?;
    assert!(matches!(
        read_project(&pool, &f, &key).await,
        Err(EvidenceError::Attestation)
    ));
    sqlx::query("update environments set toolchain=$1 where id='test-public'")
        .bind(&f.attestation.environment.toolchain)
        .execute(&pool)
        .await?;
    sqlx::query("update builds set toolchain='another' where id=(select build_id from verifications where id=$1)")
        .bind(f.verification).execute(&pool).await?;
    assert!(matches!(
        read_project(&pool, &f, &key).await,
        Err(EvidenceError::Attestation)
    ));
    sqlx::query(
        "update builds set toolchain=$2 where id=(select build_id from verifications where id=$1)",
    )
    .bind(f.verification)
    .bind(&f.attestation.environment.toolchain)
    .execute(&pool)
    .await?;
    sqlx::query("update environments set packages=$1 where id='test-public'")
        .bind(serde_json::json!({"other":"pinned"}))
        .execute(&pool)
        .await?;
    assert!(matches!(
        read_project(&pool, &f, &key).await,
        Err(EvidenceError::Attestation)
    ));
    Ok(())
}

#[tokio::test]
async fn public_project_never_accepts_unsigned_or_unsealed_evidence() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let f = project_fixture(&pool, "public", None).await?;
    let (signer1, key1) = signer(1);
    let (_, key2) = signer(2);
    assert!(matches!(
        read_project(&pool, &f, &key1).await,
        Err(EvidenceError::Unsigned)
    ));
    insert_head(
        &pool,
        &signer1.sign_head(f.entry.seq, &f.entry.entry_sha256),
    )
    .await?;
    assert!(matches!(
        read_project(&pool, &f, &key2).await,
        Err(EvidenceError::Inclusion(_))
    ));
    sqlx::query("update verifications set attestation=attestation || '{\"unexpected\":true}'::jsonb where id=$1").bind(f.verification).execute(&pool).await?;
    assert!(matches!(
        read_project(&pool, &f, &key1).await,
        Err(EvidenceError::Attestation)
    ));
    sqlx::query("update verifications set attestation=$2 where id=$1")
        .bind(f.verification)
        .bind(serde_json::to_value(&f.attestation)?)
        .execute(&pool)
        .await?;
    sqlx::query("update verifications set attestation=attestation || jsonb_build_object('padding',repeat('x',$2)) where id=$1")
        .bind(f.verification).bind((MAX_ATTESTATION_BYTES+1) as i32).execute(&pool).await?;
    assert!(matches!(
        read_project(&pool, &f, &key1).await,
        Err(EvidenceError::Bound)
    ));
    sqlx::query("update verifications set attestation=$2 where id=$1")
        .bind(f.verification)
        .bind(serde_json::to_value(&f.attestation)?)
        .execute(&pool)
        .await?;
    sqlx::query("delete from log_heads where seq=$1")
        .bind(f.entry.seq as i64)
        .execute(&pool)
        .await?;
    sqlx::query("delete from log_entries where seq=$1")
        .bind(f.entry.seq as i64)
        .execute(&pool)
        .await?;
    assert!(matches!(
        read_project(&pool, &f, &key1).await,
        Err(EvidenceError::MissingEntry)
    ));
    Ok(())
}

#[tokio::test]
async fn native_source_and_public_pair_are_not_repository_project_evidence() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let pair = fixture(&pool, "public-pair", false).await?;
    let mut attestation = sample();
    attestation.environment.id = "test".into();
    let revision = "a".repeat(64);
    attestation.subject = Subject::Source(crate::attestation::SourceSubject {
        revision_sha256: revision.clone(),
        toolchain: attestation.environment.toolchain.clone(),
        input: crate::attestation::InputFile {
            role: "source".into(),
            module: "Proof".into(),
            path: "Proof.lean".into(),
            sha256: "b".repeat(64),
            bytes: 16,
        },
        lakefile_sha256: "c".repeat(64),
        manifest_sha256: "d".repeat(64),
    });
    sqlx::query("insert into sources(id,name,kind) values ('native','native','library') on conflict do nothing").execute(&pool).await?;
    let candidate: Uuid = sqlx::query_scalar("insert into candidates(source_id,external_id,kind,visibility) values ('native',$1,'build','private') returning id").bind(&revision).fetch_one(&pool).await?;
    let run = Uuid::new_v4();
    runs::create_run(&pool, run, Some(candidate), None, "project", "qed", "test").await?;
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
    tx.commit().await?;
    let (signer, key) = signer(1);
    insert_head(
        &pool,
        &signer.sign_head(recorded.log_entry.seq, &recorded.log_entry.entry_sha256),
    )
    .await?;
    let request = PublicProjectEvidenceRequest {
        verification_id: recorded.verification_id,
        attestation_sha256: &attestation.attestation_sha256,
    };
    assert!(
        public_project_log_evidence(&pool, &request, &key)
            .await?
            .is_none()
    );
    let request = PublicProjectEvidenceRequest {
        verification_id: pair.verification,
        attestation_sha256: &pair.attestation.attestation_sha256,
    };
    assert!(
        public_project_log_evidence(&pool, &request, &key)
            .await?
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn sealed_project_identity_requires_matching_actual_fetch_outputs() -> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let (signer, key) = signer(1);
    type Change = fn(&mut Attestation);
    let variants: [(&str, Change); 8] = [
        ("missing-fetch", |a| {
            a.steps.remove(0);
        }),
        ("wrong-commit", |a| {
            a.steps[0]
                .outputs
                .insert("commit".into(), serde_json::json!("b".repeat(40)));
        }),
        ("wrong-path", |a| {
            a.steps[0]
                .outputs
                .insert("path".into(), serde_json::json!("Other"));
        }),
        ("wrong-toolchain", |a| {
            a.steps[0].outputs.insert(
                "lean_toolchain".into(),
                serde_json::json!("another-toolchain"),
            );
        }),
        ("wrong-manifest", |a| {
            a.steps[0]
                .outputs
                .insert("manifest_sha256".into(), serde_json::json!("e".repeat(64)));
        }),
        ("wrong-exit", |a| {
            a.steps[0].exit_code = Some(1);
        }),
        ("duplicate-fetch", |a| {
            a.steps.insert(0, a.steps[0].clone());
        }),
        ("advisory-fetch", |a| {
            a.steps[0].counts = false;
        }),
    ];
    for (name, change) in variants {
        let f = project_fixture_with(&pool, name, Some("Lean/Project"), change).await?;
        insert_head(&pool, &signer.sign_head(f.entry.seq, &f.entry.entry_sha256)).await?;
        assert!(
            matches!(
                read_project(&pool, &f, &key).await,
                Err(EvidenceError::Attestation)
            ),
            "{name}"
        );
    }
    Ok(())
}

mod admission;

mod retry;
