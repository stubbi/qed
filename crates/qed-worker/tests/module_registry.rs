//! The worker's lookup of module records (ADR 0023): a run finds what an earlier run recorded,
//! as its requester sees it, with an attestation the pipeline accepts. Needs `DATABASE_URL`;
//! skipped without it.

use std::collections::BTreeMap;

use qed_core::attestation::{
    Attestation, Claim, DeclarationsDigest, EnvironmentRecord, Evidence, InputFile, PairSubject,
    RunInfo, SCHEMA, Subject, Tool,
};
use qed_core::db::modules::{self, NewModule};
use qed_core::module;
use qed_core::run::{RunResult, StepKind, StepRecord, StepVerdict};
use qed_verify::reuse::{self, ModuleRegistry};
use qed_worker::modules::DbModules;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

const LEAN: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const ENV: &str = "v4.33.1-core";

async fn pool() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL").ok()?;
    let admin = qed_core::db::connect(&url, 2, 60_000)
        .await
        .expect("DATABASE_URL is set, so the database must answer");
    qed_core::db::create_trgm(&admin).await.unwrap();
    let schema = format!("t_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("create schema {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let sep = if url.contains('?') { '&' } else { '?' };
    let pool = qed_core::db::connect(
        &format!("{url}{sep}options=-csearch_path%3D{schema},public"),
        4,
        60_000,
    )
    .await
    .unwrap();
    qed_core::db::migrate(&pool).await.unwrap();
    Some(pool)
}

fn step(idx: u32, name: &str, kind: StepKind, outputs: serde_json::Value) -> StepRecord {
    StepRecord {
        idx,
        name: name.into(),
        kind,
        command: vec![],
        image: "local:x".into(),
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

/// A passing pair whose one challenge module, `source`, compiled to `compiled`.
fn pair(source: &str, compiled: &str) -> Attestation {
    let steps = vec![
        step(
            0,
            "build:challenge:Statements.A",
            StepKind::Build,
            json!({"olean_sha256": compiled}),
        ),
        step(1, "check:modules", StepKind::Analyze, json!({})),
        step(
            2,
            "kernel:lean",
            StepKind::Kernel,
            json!({"input": "fresh", "own": true, "family": "lean"}),
        ),
        step(
            3,
            "kernel:lean4lean",
            StepKind::Kernel,
            json!({"input": "fresh", "own": false, "family": "lean4lean"}),
        ),
    ];
    Attestation {
        schema: SCHEMA.into(),
        research_dependency: None,
        library_replay: None,
        subject: Subject::Pair(PairSubject {
            source: "s".into(),
            external_id: source.into(),
            origin: None,
            inputs: vec![InputFile {
                role: "challenge".into(),
                module: "Statements.A".into(),
                path: "A.lean".into(),
                sha256: source.into(),
                bytes: 1,
            }],
            target: "Statements.A.main".into(),
            target_module: "Statements.A".into(),
            candidates: vec![],
        }),
        environment: EnvironmentRecord {
            id: ENV.into(),
            toolchain: "leanprover/lean4:v4.33.1".into(),
            lean_githash: String::new(),
            packages: BTreeMap::new(),
            images: BTreeMap::new(),
            tools: vec![Tool {
                name: "lean".into(),
                version: "v4.33.1".into(),
                sha256: LEAN.into(),
                from: "leanprover/lean4:v4.33.1".into(),
            }],
            verifier: "qed-verify test".into(),
            verifier_sha256: String::new(),
            kernel_profile: "test".into(),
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
            run_id: "r".into(),
            started_at: "2026-12-07T00:00:00Z".into(),
            finished_at: "2026-12-07T00:01:00Z".into(),
            host: "h".into(),
            limits: BTreeMap::new(),
        },
        export_check: None,
        attestation_sha256: String::new(),
    }
    .seal()
    .unwrap()
}

async fn identity(pool: &PgPool, handle: &str) -> Uuid {
    sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('agent', $1, $1) returning id",
    )
    .bind(handle)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A candidate, and a verification of it whose attestation is `att`, recorded with the modules
/// `att` lets QED record. Returns the candidate.
async fn recorded(pool: &PgPool, n: u32, owner: Option<Uuid>, att: &Attestation) -> Uuid {
    let visibility = if owner.is_some() { "private" } else { "public" };
    sqlx::query(
        "insert into sources (id, name, kind) values ('s', 's', 'library') on conflict do nothing",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into environments (id, toolchain) values ($1, 'leanprover/lean4:v4.33.1') on conflict do nothing",
    )
    .bind(ENV)
    .execute(pool)
    .await
    .unwrap();
    let candidate: Uuid = sqlx::query_scalar(
        "insert into candidates (source_id, external_id, kind, visibility, owner_id)
         values ('s', $1, 'pair', $2, $3) returning id",
    )
    .bind(format!("c{n}"))
    .bind(visibility)
    .bind(owner)
    .fetch_one(pool)
    .await
    .unwrap();
    let vid: Uuid = sqlx::query_scalar(
        "insert into verifications (candidate_id, environment_id, verifier_version, started_at,
             finished_at, result, attestation, attestation_sha256, visibility)
         values ($1, $2, 'test', now(), now(), 'pass', $3, $4, $5) returning id",
    )
    .bind(candidate)
    .bind(ENV)
    .bind(serde_json::to_value(att).unwrap())
    .bind(&att.attestation_sha256)
    .bind(visibility)
    .fetch_one(pool)
    .await
    .unwrap();
    let new: Vec<NewModule> = module::recordable(att)
        .into_iter()
        .map(|m| NewModule {
            compiled_sha256: m.compiled_sha256.clone(),
            compiled_bytes: 100,
            step: m.step.clone(),
            inputs: m.inputs,
        })
        .collect();
    let mut tx = pool.begin().await.unwrap();
    modules::record(&mut tx, vid, module::status(att), &new)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    candidate
}

#[tokio::test]
async fn a_run_finds_what_its_requester_may_see_with_an_attestation_the_pipeline_accepts() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let public_src = "a".repeat(64);
    let private_src = "b".repeat(64);
    let public = pair(&public_src, &"c".repeat(64));
    let private = pair(&private_src, &"d".repeat(64));
    let alice = identity(&pool, "agent:alice").await;
    let bob = identity(&pool, "agent:bob").await;
    let public_run = recorded(&pool, 1, None, &public).await;
    let alices_run = recorded(&pool, 2, Some(alice), &private).await;
    let bobs_run = recorded(&pool, 3, Some(bob), &pair(&"e".repeat(64), &"f".repeat(64))).await;
    let public_key = module::recordable(&public)[0].key.clone();
    let private_key = module::recordable(&private)[0].key.clone();

    for candidate in [public_run, alices_run, bobs_run] {
        let registry = DbModules::for_candidate(&pool, candidate).await.unwrap();
        let found = registry.find(&public_key).await.expect("a public record");
        assert_eq!(found.compiled_sha256, "c".repeat(64));
        assert_eq!(found.compiled_bytes, 100);
        assert_eq!(found.attestation, public);
        assert_eq!(
            reuse::refusal(&public_key, &found),
            None,
            "the pipeline accepts what the worker hands it"
        );
    }
    let alices = DbModules::for_candidate(&pool, alices_run).await.unwrap();
    assert_eq!(alices.viewer(), Some(alice));
    let found = alices
        .find(&private_key)
        .await
        .expect("its own private record");
    assert_eq!(reuse::refusal(&private_key, &found), None);
    for candidate in [public_run, bobs_run] {
        let registry = DbModules::for_candidate(&pool, candidate).await.unwrap();
        assert!(
            registry.find(&private_key).await.is_none(),
            "a private record is not seen by another requester, nor by a public run"
        );
    }
    let missing = "0".repeat(64);
    assert!(
        DbModules::for_candidate(&pool, public_run)
            .await
            .unwrap()
            .find(&missing)
            .await
            .is_none()
    );
}

/// A database that does not answer makes the lookup a miss, never a failed run.
#[tokio::test]
async fn a_lookup_that_cannot_reach_the_database_is_a_miss() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let candidate = recorded(&pool, 1, None, &pair(&"a".repeat(64), &"c".repeat(64))).await;
    let registry = DbModules::for_candidate(&pool, candidate).await.unwrap();
    pool.close().await;
    assert!(registry.find(&"0".repeat(64)).await.is_none());
}

/// A lookup the database holds up past the registry's timeout is a miss, and the run goes on to
/// build the module.
#[tokio::test]
async fn a_lookup_that_waits_past_its_timeout_is_a_miss() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let att = pair(&"a".repeat(64), &"c".repeat(64));
    let candidate = recorded(&pool, 1, None, &att).await;
    let key = module::recordable(&att)[0].key.clone();
    let registry = DbModules::for_candidate(&pool, candidate)
        .await
        .unwrap()
        .with_lookup_timeout(std::time::Duration::from_millis(200));
    assert!(
        registry.find(&key).await.is_some(),
        "found while nothing holds the table"
    );
    // Another session holds the table, so the lookup waits.
    let mut holder = pool.begin().await.unwrap();
    sqlx::query("lock table module_records in access exclusive mode")
        .execute(&mut *holder)
        .await
        .unwrap();
    let started = std::time::Instant::now();
    assert!(
        registry.find(&key).await.is_none(),
        "a miss past the timeout"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "the lookup gave up at its timeout, after {:?}",
        started.elapsed()
    );
    holder.rollback().await.unwrap();
}
