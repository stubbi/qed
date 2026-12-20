use super::*;
use crate::attestation::{
    Attestation, Claim, DeclarationsDigest, EnvironmentRecord, Evidence, InputFile, PairSubject,
    RunInfo, SCHEMA, Subject, Tool,
};
use crate::blob::{LocalBlobStore, key_for};
use crate::db::{log::insert_head, modules::NewModule, record, registry::CandidateInput, runs};
use crate::log::LogSigner;
use crate::run::{RunResult, StepKind, StepRecord, StepVerdict};
use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::SigningKey;
use serde_json::json;
use std::collections::BTreeMap;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

const ENV: &str = "private-pilot-fixture";
const PART_BYTES: &[u8] = b"ordinary compiled module fixture";
const B_BYTES: &[u8] = b"second ordinary compiled module fixture";

fn sign() -> (LogSigner, VerifyingKey) {
    let seed = [27; 32];
    (
        LogSigner::from_seed_base64(&STANDARD.encode(seed)).unwrap(),
        SigningKey::from_bytes(&seed).verifying_key(),
    )
}

fn step(idx: u32, name: &str, kind: StepKind, outputs: serde_json::Value) -> StepRecord {
    StepRecord {
        idx,
        name: name.into(),
        kind,
        command: vec![],
        image: "fixture".into(),
        sandbox: "job:gvisor-qed".into(),
        started_at: "2026-12-07T00:00:00Z".into(),
        finished_at: "2026-12-07T00:00:01Z".into(),
        wall_ms: 1,
        cpu_ms: 1,
        peak_memory_bytes: 1,
        exit_code: Some(0),
        signal: None,
        verdict: StepVerdict::Ok,
        counts: true,
        reason: String::new(),
        log: None,
        outputs: serde_json::from_value(outputs).unwrap(),
    }
}

fn base_attestation(run: Uuid, sha: &str, b_sha: &str) -> Attestation {
    let steps = vec![
        step(
            0,
            "build:challenge:Pilot.A",
            StepKind::Build,
            json!({"olean_sha256":sha}),
        ),
        step(
            1,
            "build:challenge:Pilot.B",
            StepKind::Build,
            json!({"olean_sha256":b_sha}),
        ),
        step(2, "check:modules", StepKind::Analyze, json!({})),
        step(
            3,
            "kernel:lean",
            StepKind::Kernel,
            json!({"input":"fresh","own":true,"family":"lean"}),
        ),
        step(
            4,
            "kernel:lean4lean",
            StepKind::Kernel,
            json!({"input":"fresh","own":false,"family":"lean4lean"}),
        ),
    ];
    Attestation {
        schema: SCHEMA.into(),
        research_dependency: None,
        library_replay: None,
        subject: Subject::Pair(PairSubject {
            source: "s".into(),
            external_id: "base".into(),
            origin: None,
            inputs: vec![
                InputFile {
                    role: "challenge".into(),
                    module: "Pilot.A".into(),
                    path: "A.lean".into(),
                    sha256: "1".repeat(64),
                    bytes: 1,
                },
                InputFile {
                    role: "challenge".into(),
                    module: "Pilot.B".into(),
                    path: "B.lean".into(),
                    sha256: "3".repeat(64),
                    bytes: 1,
                },
            ],
            target: "Pilot.A.t".into(),
            target_module: "Pilot.A".into(),
            candidates: vec![],
        }),
        environment: EnvironmentRecord {
            id: ENV.into(),
            toolchain: "test".into(),
            lean_githash: String::new(),
            packages: BTreeMap::new(),
            images: BTreeMap::new(),
            tools: vec![Tool {
                name: "lean".into(),
                version: "test".into(),
                sha256: "2".repeat(64),
                from: "test".into(),
            }],
            verifier: "qed-verify test".into(),
            verifier_sha256: String::new(),
            kernel_profile: "fixture".into(),
            library: None,
        },
        evidence: Evidence {
            exports: vec![],
            declarations: DeclarationsDigest {
                count: 0,
                sha256: String::new(),
            },
            reference_constants: 0,
            reference_sha256: String::new(),
        },
        claim: Claim {
            result: RunResult::of_steps(&steps),
            reason: String::new(),
            polarity: None,
            theorem: None,
            target: None,
            axioms: vec![],
            conditional: false,
            kernels: BTreeMap::new(),
            comparisons: vec![],
        },
        steps,
        run: RunInfo {
            runner: "qed".into(),
            operated_by: "qed".into(),
            run_id: run.to_string(),
            started_at: "2026-12-07T00:00:00Z".into(),
            finished_at: "2026-12-07T00:01:00Z".into(),
            host: "fixture".into(),
            limits: BTreeMap::new(),
        },
        export_check: None,
        attestation_sha256: String::new(),
    }
    .seal()
    .unwrap()
}

async fn owner(pool: &PgPool, name: &str) -> anyhow::Result<Uuid> {
    let id: Uuid = sqlx::query_scalar(
        "insert into identities(kind,handle,display_name) values ('agent',$1,$1) returning id",
    )
    .bind(name)
    .fetch_one(pool)
    .await?;
    sqlx::query("insert into verification_clients(owner_id,environments,items_per_hour,in_flight,bytes_per_hour,enabled) values($1,array[$2],4,4,100000,true)").bind(id).bind(ENV).execute(pool).await?;
    Ok(id)
}

async fn run_fixture(
    pool: &PgPool,
    owner: Option<Uuid>,
    name: &str,
    job_state: &str,
) -> anyhow::Result<(Uuid, Uuid)> {
    let visibility = if owner.is_some() { "private" } else { "public" };
    let candidate:Uuid=sqlx::query_scalar("insert into candidates(source_id,external_id,kind,visibility,owner_id,state) values ('s',$1,'pair',$2,$3,'running') returning id").bind(name).bind(visibility).bind(owner).fetch_one(pool).await?;
    let job: Uuid =
        sqlx::query_scalar("insert into jobs(kind,state) values('verify',$1) returning id")
            .bind(job_state)
            .fetch_one(pool)
            .await?;
    if let Some(owner) = owner {
        let batch:Uuid=sqlx::query_scalar("insert into verification_batches(owner_id,request_id,request_sha256,item_count,body_bytes) values($1,$2,$3,1,100) returning id").bind(owner).bind(Uuid::new_v4()).bind("a".repeat(64)).fetch_one(pool).await?;
        sqlx::query("insert into verification_batch_items(batch_id,ordinal,client_key,candidate_id,job_id) values($1,0,'item',$2,$3)").bind(batch).bind(candidate).bind(job).execute(pool).await?;
    }
    let run = Uuid::new_v4();
    runs::create_run(pool, run, Some(candidate), Some(job), "pair", "qed", ENV).await?;
    Ok((run, candidate))
}

struct Fixture {
    owner: Uuid,
    run: Uuid,
    expected: ExpectedPart,
    second: ExpectedPart,
    key: VerifyingKey,
    _temp: tempfile::TempDir,
    work: PathBuf,
    blobs: LocalBlobStore,
    blob_root: PathBuf,
}
impl Fixture {
    async fn make(pool: &PgPool) -> anyhow::Result<Self> {
        sqlx::query("insert into sources(id,name,kind) values('s','s','library')")
            .execute(pool)
            .await?;
        sqlx::query("insert into environments(id,toolchain) values($1,'test')")
            .bind(ENV)
            .execute(pool)
            .await?;
        let temp = tempfile::tempdir()?;
        let base_root = temp.path().canonicalize()?;
        let blob_root = base_root.join("blobs");
        let blobs = LocalBlobStore::new(&blob_root);
        let sha = blobs.put(PART_BYTES.to_vec()).await?;
        let b_sha = blobs.put(B_BYTES.to_vec()).await?;
        let owner = owner(pool, "owner").await?;
        let (base, candidate) = run_fixture(pool, Some(owner), "base", "done").await?;
        let att = base_attestation(base, &sha, &b_sha);
        let built = crate::module::recordable(&att);
        assert_eq!(built.len(), 2);
        let mut tx = pool.begin().await?;
        let recorded = record::record(
            &mut tx,
            base,
            Some(CandidateInput::initial(candidate)),
            None,
            &att,
            &[],
            &[],
        )
        .await?;
        assert_eq!(
            modules::record(
                &mut tx,
                recorded.verification_id,
                "unchecked",
                &[
                    NewModule {
                        inputs: built[0].inputs.clone(),
                        compiled_sha256: sha.clone(),
                        compiled_bytes: PART_BYTES.len() as u64,
                        step: built[0].step.clone()
                    },
                    NewModule {
                        inputs: built[1].inputs.clone(),
                        compiled_sha256: b_sha.clone(),
                        compiled_bytes: B_BYTES.len() as u64,
                        step: built[1].step.clone()
                    }
                ]
            )
            .await?,
            2
        );
        tx.commit().await?;
        let (signer, key) = sign();
        insert_head(
            pool,
            &signer.sign_head(recorded.log_entry.seq, &recorded.log_entry.entry_sha256),
        )
        .await?;
        let (run, _) = run_fixture(pool, Some(owner), "fresh", "running").await?;
        let work = base_root.join(format!("qed-run-{run}"));
        std::fs::create_dir(&work)?;
        let expected = ExpectedPart {
            verification_id: recorded.verification_id,
            attestation_sha256: att.attestation_sha256.clone(),
            module_key: built[0].key.clone(),
            module: built[0].inputs.module.clone(),
            compiled_sha256: sha,
            compiled_bytes: PART_BYTES.len() as u64,
        };
        let second = ExpectedPart {
            verification_id: recorded.verification_id,
            attestation_sha256: att.attestation_sha256,
            module_key: built[1].key.clone(),
            module: built[1].inputs.module.clone(),
            compiled_sha256: b_sha,
            compiled_bytes: B_BYTES.len() as u64,
        };
        Ok(Self {
            owner,
            run,
            expected,
            second,
            key,
            _temp: temp,
            work,
            blobs,
            blob_root,
        })
    }
    async fn materialize(&self, pool: &PgPool) -> anyhow::Result<MaterializedDependencies> {
        materialize(
            pool,
            &self.blobs,
            self.owner,
            self.run,
            &self.key,
            &self.work,
            std::slice::from_ref(&self.expected),
            &BTreeSet::new(),
        )
        .await
    }
}

#[tokio::test]
async fn exact_private_bytes_and_inclusion_are_copied_read_only() -> anyhow::Result<()> {
    let Some(pool) = crate::db::testdb::pool().await else {
        return Ok(());
    };
    let f = Fixture::make(&pool).await?;
    let materialized = f.materialize(&pool).await?;
    let root = materialized.root();
    assert_eq!(root, f.work.join("verified-deps"));
    let part = &materialized.parts()[0];
    assert_eq!(part.relative_path(), Path::new("Pilot/A.olean"));
    assert_eq!(part.evidence().scope(), EvidenceScope::Private(f.owner));
    assert_eq!(
        part.evidence().verification_id(),
        f.expected.verification_id
    );
    assert_eq!(
        part.evidence().inclusion().target().attestation_sha256,
        f.expected.attestation_sha256
    );
    let path = root.join(part.relative_path());
    assert_eq!(std::fs::read(&path)?, PART_BYTES);
    assert_eq!(std::fs::symlink_metadata(&path)?.nlink(), 1);
    assert_eq!(std::fs::metadata(&path)?.mode() & 0o777, 0o444);
    assert_eq!(std::fs::metadata(root.join("Pilot"))?.mode() & 0o777, 0o555);
    assert_eq!(std::fs::metadata(root)?.mode() & 0o777, 0o555);
    assert!(
        f.materialize(&pool).await.is_err(),
        "never adopt a pre-existing dependency root"
    );
    assert_eq!(std::fs::read(&path)?, PART_BYTES);
    let scratch = f.work.join("scratch");
    std::fs::create_dir(&scratch)?;
    materialized.validate_reader_paths(
        &[root.into()],
        std::slice::from_ref(&scratch),
        &[],
        None,
    )?;
    assert!(
        materialized
            .validate_reader_paths(&[root.into()], std::slice::from_ref(&f.work), &[], None)
            .is_err()
    );
    let saved = root.to_owned();
    drop(materialized);
    assert!(!saved.exists());
    Ok(())
}

#[tokio::test]
async fn destination_and_base_must_belong_to_the_trusted_private_owner() -> anyhow::Result<()> {
    let Some(pool) = crate::db::testdb::pool().await else {
        return Ok(());
    };
    let f = Fixture::make(&pool).await?;
    let other = owner(&pool, "other").await?;
    for who in [None, Some(other)] {
        let (run, _) = run_fixture(&pool, who, &format!("fresh-{who:?}"), "running").await?;
        let work = f.work.parent().unwrap().join(format!("qed-run-{run}"));
        std::fs::create_dir(&work)?;
        assert!(
            materialize(
                &pool,
                &f.blobs,
                f.owner,
                run,
                &f.key,
                &work,
                std::slice::from_ref(&f.expected),
                &BTreeSet::new()
            )
            .await
            .is_err()
        );
        assert!(!work.join("verified-deps").exists());
        if let Some(other_owner) = who {
            // Eligible destination for the other owner, but the exact base is not theirs.
            assert!(
                materialize(
                    &pool,
                    &f.blobs,
                    other_owner,
                    run,
                    &f.key,
                    &work,
                    std::slice::from_ref(&f.expected),
                    &BTreeSet::new()
                )
                .await
                .is_err()
            );
            assert!(!work.join("verified-deps").exists());
        }
    }
    let wrong = SigningKey::from_bytes(&[44; 32]).verifying_key();
    assert!(
        materialize(
            &pool,
            &f.blobs,
            f.owner,
            f.run,
            &wrong,
            &f.work,
            std::slice::from_ref(&f.expected),
            &BTreeSet::new()
        )
        .await
        .is_err()
    );
    assert!(!f.work.join("verified-deps").exists());
    Ok(())
}

#[tokio::test]
async fn exact_copy_rejects_incomplete_different_or_oversized_transport() -> anyhow::Result<()> {
    let Some(pool) = crate::db::testdb::pool().await else {
        return Ok(());
    };
    let f = Fixture::make(&pool).await?;
    let stored = f.blob_root.join(key_for(&f.expected.compiled_sha256));
    for data in [
        b"short".to_vec(),
        vec![b'x'; PART_BYTES.len()],
        vec![b'y'; PART_BYTES.len() + 1],
    ] {
        std::fs::write(&stored, data)?;
        assert!(f.materialize(&pool).await.is_err());
        assert!(!f.work.join("verified-deps").exists());
    }
    std::fs::remove_file(&stored)?;
    assert!(f.materialize(&pool).await.is_err());
    assert!(!f.work.join("verified-deps").exists());
    Ok(())
}

#[tokio::test]
async fn part_path_hash_and_size_are_pinned_before_copy() -> anyhow::Result<()> {
    let Some(pool) = crate::db::testdb::pool().await else {
        return Ok(());
    };
    let f = Fixture::make(&pool).await?;
    for mut pin in [
        f.expected.clone(),
        f.expected.clone(),
        f.expected.clone(),
        f.expected.clone(),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, mut p)| {
        match i {
            0 => p.module = "Init.A".into(),
            1 => p.module = "Other.A".into(),
            2 => p.compiled_sha256 = "d".repeat(64),
            _ => p.compiled_bytes += 1,
        };
        p
    }) {
        assert!(
            materialize(
                &pool,
                &f.blobs,
                f.owner,
                f.run,
                &f.key,
                &f.work,
                std::slice::from_mut(&mut pin),
                &BTreeSet::new()
            )
            .await
            .is_err()
        );
        assert!(!f.work.join("verified-deps").exists());
    }
    let reserved = BTreeSet::from(["Pilot".into()]);
    assert!(
        materialize(
            &pool,
            &f.blobs,
            f.owner,
            f.run,
            &f.key,
            &f.work,
            std::slice::from_ref(&f.expected),
            &reserved
        )
        .await
        .is_err()
    );
    assert!(!f.work.join("verified-deps").exists());
    Ok(())
}

#[test]
fn only_the_one_dependency_root_can_be_mounted_read_only() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let work = temp.path().canonicalize()?;
    let root = work.join("verified-deps");
    std::fs::create_dir(&root)?;
    let file = root.join("A.olean");
    std::fs::write(&file, "fixture")?;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444))?;
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555))?;
    let alias = work.join("alias");
    std::os::unix::fs::symlink(&root, &alias)?;
    let sibling = work.join("scratch");
    std::fs::create_dir(&sibling)?;
    validate_mounts(
        &work,
        std::slice::from_ref(&root),
        std::slice::from_ref(&sibling),
        &[],
        None,
    )?;
    for p in [&work, &root, &file, &alias, &alias.join("new")] {
        assert!(
            validate_mounts(
                &work,
                std::slice::from_ref(&root),
                std::slice::from_ref(p),
                &[],
                None
            )
            .is_err()
        );
        assert!(
            validate_mounts(
                &work,
                std::slice::from_ref(&root),
                &[],
                std::slice::from_ref(p),
                None
            )
            .is_err()
        );
        assert!(validate_mounts(&work, std::slice::from_ref(&root), &[], &[], Some(p)).is_err());
    }
    for p in [&work, &file, &alias] {
        assert!(validate_mounts(&work, std::slice::from_ref(p), &[], &[], None).is_err());
    }
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[tokio::test]
async fn a_two_part_bundle_is_complete_or_absent() -> anyhow::Result<()> {
    let Some(pool) = crate::db::testdb::pool().await else {
        return Ok(());
    };
    let f = Fixture::make(&pool).await?;
    let parts = [f.expected.clone(), f.second.clone()];
    let bundle = materialize(
        &pool,
        &f.blobs,
        f.owner,
        f.run,
        &f.key,
        &f.work,
        &parts,
        &BTreeSet::new(),
    )
    .await?;
    assert_eq!(bundle.parts().len(), 2);
    assert_eq!(
        std::fs::read(bundle.root().join("Pilot/A.olean"))?,
        PART_BYTES
    );
    assert_eq!(std::fs::read(bundle.root().join("Pilot/B.olean"))?, B_BYTES);
    assert_eq!(
        bundle.parts()[0].evidence().inclusion(),
        bundle.parts()[1].evidence().inclusion()
    );
    drop(bundle);
    assert!(!f.work.join("verified-deps").exists());
    // A failed second transport must leave no staged first part.
    std::fs::remove_file(f.blob_root.join(key_for(&f.second.compiled_sha256)))?;
    assert!(
        materialize(
            &pool,
            &f.blobs,
            f.owner,
            f.run,
            &f.key,
            &f.work,
            &parts,
            &BTreeSet::new()
        )
        .await
        .is_err()
    );
    assert!(!f.work.join("verified-deps").exists());
    Ok(())
}

#[test]
fn plan_rejects_case_aliases_duplicates_and_aggregate_overflow() {
    let a = ExpectedPart {
        verification_id: Uuid::new_v4(),
        attestation_sha256: "1".repeat(64),
        module_key: "2".repeat(64),
        module: "Pilot.A".into(),
        compiled_sha256: "3".repeat(64),
        compiled_bytes: 1,
    };
    let mut b = a.clone();
    b.module_key = "4".repeat(64);
    b.module = "pilot.B".into();
    assert!(checked_plan(&[a.clone(), b.clone()], &BTreeSet::new()).is_err());
    b.module = "Pilot.A".into();
    assert!(checked_plan(&[a.clone(), b.clone()], &BTreeSet::new()).is_err());
    b.module = "Pilot.B".into();
    b.compiled_bytes = MAX_BUNDLE_BYTES;
    assert!(checked_plan(&[a.clone(), b.clone()], &BTreeSet::new()).is_err());
    b.compiled_bytes = 1;
    assert_eq!(
        checked_plan(&[a, b], &BTreeSet::new()).unwrap(),
        vec![
            PathBuf::from("Pilot/A.olean"),
            PathBuf::from("Pilot/B.olean")
        ]
    );
}
