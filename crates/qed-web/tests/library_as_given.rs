//! A theorem whose run took its library's compiled modules as given (ADR 0021) is `unchecked`.
//! Its API note and its page say that the run names no replay of the library by the same kernels,
//! which the run's accepting kernels would otherwise contradict. Needs `DATABASE_URL`.

mod common;

use std::collections::BTreeMap;

use axum::http::StatusCode;
use common::*;
use qed_core::attestation::{
    Attestation, Claim, DeclarationsDigest, EnvironmentRecord, Evidence, PairSubject, RunInfo,
    SCHEMA, Subject,
};
use qed_core::run::{RunResult, StepKind, StepRecord, StepVerdict};
use serde_json::{Value, json};

/// A sealed v4.33.1 run whose two counted kernels read `input`, in an environment with `packages`.
fn run(input: &str, packages: BTreeMap<String, String>) -> Value {
    let kernel = |name: &str, family: &str, own: bool| StepRecord {
        idx: 0,
        name: format!("kernel:{name}"),
        kind: StepKind::Kernel,
        command: vec![],
        image: String::new(),
        sandbox: "pod:gvisor".into(),
        started_at: "2026-12-07T10:00:00Z".into(),
        finished_at: "2026-12-07T10:00:20Z".into(),
        wall_ms: 20_000,
        cpu_ms: 20_000,
        peak_memory_bytes: 0,
        exit_code: Some(0),
        signal: None,
        verdict: StepVerdict::Ok,
        counts: true,
        reason: String::new(),
        log: None,
        outputs: BTreeMap::from([
            ("input".into(), json!(input)),
            ("family".into(), json!(family)),
            ("own".into(), json!(own)),
        ]),
    };
    let a = Attestation {
        schema: SCHEMA.into(),
        research_dependency: None,
        library_replay: None,
        subject: Subject::Pair(PairSubject {
            source: "library-test".into(),
            external_id: "x-1".into(),
            origin: None,
            inputs: vec![],
            target: "T.main".into(),
            target_module: "T".into(),
            candidates: vec!["T.solution".into()],
        }),
        environment: EnvironmentRecord {
            id: "v4.33.1-library".into(),
            toolchain: "leanprover/lean4:v4.33.1".into(),
            lean_githash: "819816b".into(),
            packages,
            images: BTreeMap::new(),
            tools: vec![],
            verifier: "qed-verify 0.1.0".into(),
            verifier_sha256: "00".into(),
            kernel_profile: "v4.33-module-replay+v4.36-advisory".into(),
        },
        steps: vec![
            kernel("lean-4.33.1", "lean", true),
            kernel("lean4lean-4.33.1", "lean4lean", false),
        ],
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
            result: RunResult::Pass,
            reason: String::new(),
            polarity: None,
            theorem: None,
            target: None,
            axioms: vec![],
            conditional: false,
            kernels: BTreeMap::new(),
            comparisons: vec![],
        },
        run: RunInfo {
            runner: "qed".into(),
            operated_by: "qed".into(),
            run_id: "r".into(),
            started_at: "2026-12-07T10:00:00Z".into(),
            finished_at: "2026-12-07T10:00:40Z".into(),
            host: "test".into(),
            limits: BTreeMap::new(),
        },
        export_check: None,
        attestation_sha256: String::new(),
    };
    serde_json::to_value(a).unwrap()
}

#[tokio::test]
async fn an_unchecked_theorem_says_its_library_was_not_replayed() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = db.pool.clone();
    seed(&pool).await;
    let a = app_seeded(&pool, |_| {}).await;
    let rows: Vec<(String, String, uuid::Uuid)> = sqlx::query_as(
        "select distinct on (t.latest_verification_id) p.slug, t.name, t.latest_verification_id
         from theorems t
         join projects p on p.id = t.project_id
         where t.status = 'verified' and t.visibility = 'public' and t.name ~ '^[A-Za-z0-9_.]+$'
           and t.latest_verification_id is not null
         order by t.latest_verification_id, t.slug limit 2",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        rows.len(),
        2,
        "the seed has two verified theorems from two runs"
    );
    let (library, core) = (&rows[0], &rows[1]);
    let mathlib = BTreeMap::from([("mathlib".to_string(), "0df444a3".to_string())]);
    for (row, attestation) in [
        (library, run("module", mathlib)),
        (core, run("module", BTreeMap::new())),
    ] {
        sqlx::query("update verifications set attestation = $2 where id = $1")
            .bind(row.2)
            .bind(attestation)
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query("update theorems set status = 'unchecked' where latest_verification_id = any($1)")
        .bind(vec![library.2, core.2])
        .execute(&pool)
        .await
        .unwrap();

    assert!(
        qed_core::read::verifications::took_library_as_given(&pool, library.2)
            .await
            .unwrap()
    );
    assert!(
        !qed_core::read::verifications::took_library_as_given(&pool, core.2)
            .await
            .unwrap()
    );
    let note = |project: String, name: String| {
        let uri = format!("/api/v1/theorems/{project}/{}", qed_web::util::seg(&name));
        let a = &a;
        async move {
            let r = a.get(&uri).await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.body);
            let v: Value = serde_json::from_str(&r.body).unwrap();
            assert_eq!(v["status"], "unchecked");
            v["note"].as_str().unwrap().to_string()
        }
    };
    let library_note = note(library.0.clone(), library.1.clone()).await;
    assert!(
        library_note.contains("The run names no replay of that library by the same kernels"),
        "{library_note}"
    );
    let core_note = note(core.0.clone(), core.1.clone()).await;
    assert!(
        core_note.starts_with("Fewer kernels accepted"),
        "{core_note}"
    );

    let page = |project: String, name: String| {
        let (a, pool) = (&a, &pool);
        async move {
            let uri = theorem_page(pool, &format!("{project}/{name}")).await;
            a.get(&uri).await.body
        }
    };
    let library_page = page(library.0.clone(), library.1.clone()).await;
    assert!(
        library_page.contains(
            "The run names no replay of that library by the same kernels, so QED does not list it"
        ),
        "{library_page}"
    );
    let core_page = page(core.0.clone(), core.1.clone()).await;
    assert!(core_page.contains("Fewer kernels accepted it"));
    assert!(!core_page.contains("replay of that library"));
    db.drop().await;
}
