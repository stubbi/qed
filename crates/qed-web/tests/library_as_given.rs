//! A theorem whose run took its library's compiled modules as given (ADR 0021) with no basis QED
//! accepts is `unchecked`. Its API note and its page say that the run's record names neither a
//! replay of the library nor QED's decision to take it as given, which the run's accepting kernels
//! would otherwise contradict. A listed theorem whose library QED takes as given (ADR 0058) says
//! that, and names the image. Needs `DATABASE_URL`.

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
            library: None,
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

    assert_eq!(
        qed_core::read::verifications::run_library(&pool, library.2)
            .await
            .unwrap(),
        qed_core::read::verifications::RunLibrary::WithoutBasis
    );
    assert_eq!(
        qed_core::read::verifications::run_library(&pool, core.2)
            .await
            .unwrap(),
        qed_core::read::verifications::RunLibrary::None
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
        library_note.contains(
            "Its record names neither a replay of that library nor QED's decision to take the library as given"
        ),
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
            "Its record names neither a replay of that library nor QED&#x27;s decision to take the library as given, so QED does not list it"
        ) || library_page.contains(
            "Its record names neither a replay of that library nor QED&#39;s decision to take the library as given, so QED does not list it"
        ),
        "{library_page}"
    );
    let core_page = page(core.0.clone(), core.1.clone()).await;
    assert!(core_page.contains("Fewer kernels accepted it"));
    assert!(!core_page.contains("replay of that library"));
    db.drop().await;
}

/// A listed theorem whose run's library QED takes as given (ADR 0058): the API names the image and
/// the decision, the note and the page say that QED did not check the library again, and neither
/// says that it did.
#[tokio::test]
async fn a_listed_theorem_names_the_library_taken_as_given() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = db.pool.clone();
    seed(&pool).await;
    let a = app_seeded(&pool, |_| {}).await;
    let (project, name, verification): (String, String, uuid::Uuid) = sqlx::query_as(
        "select p.slug, t.name, t.latest_verification_id
         from theorems t
         join projects p on p.id = t.project_id
         where t.status = 'verified' and t.visibility = 'public' and t.name ~ '^[A-Za-z0-9_.]+$'
           and t.latest_verification_id is not null
         order by t.slug limit 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let image = format!(
        "ghcr.io/stubbi/qed-env@sha256:{}",
        qed_core::library_basis::GIVEN[0].image_sha256
    );
    let mathlib = BTreeMap::from([(
        "mathlib".to_string(),
        "0df444a360eaa60ab8c11dca51a86af692955474".to_string(),
    )]);
    let mut attestation: Attestation = serde_json::from_value(run("module", mathlib)).unwrap();
    attestation.environment.id = "v4.33.1-fc-9097e2f9".into();
    attestation
        .environment
        .images
        .insert("environment".into(), image.clone());
    attestation.environment.library =
        qed_core::library_basis::LibraryRecord::of("v4.33.1-fc-9097e2f9", Some(&image));
    sqlx::query("update verifications set attestation = $2 where id = $1")
        .bind(verification)
        .bind(serde_json::to_value(&attestation).unwrap())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "update environments set packages = $2
         where id = (select environment_id from verifications where id = $1)",
    )
    .bind(verification)
    .bind(json!({"mathlib": "0df444a360eaa60ab8c11dca51a86af692955474"}))
    .execute(&pool)
    .await
    .unwrap();
    assert!(matches!(
        qed_core::read::verifications::run_library(&pool, verification)
            .await
            .unwrap(),
        qed_core::read::verifications::RunLibrary::Given { .. }
    ));

    let r = a
        .get(&format!(
            "/api/v1/theorems/{project}/{}",
            qed_web::util::seg(&name)
        ))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v["status"], "verified");
    let library = &v["environment"]["library"];
    assert_eq!(library["basis"], "given", "{library}");
    assert_eq!(library["image"], image.as_str());
    assert_eq!(library["decision"], qed_core::library_basis::DECISION);
    let library_note = library["note"].as_str().unwrap();
    assert!(library_note.contains("as given. "), "{library_note}");
    assert!(library_note.ends_with(qed_core::library_basis::GUARANTEE));
    let note = v["note"].as_str().unwrap();
    assert!(note.contains(qed_core::library_basis::GUARANTEE), "{note}");

    let r = a
        .get(&format!("/api/v1/verifications/{verification}"))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v["environment"]["library"]["basis"], "given");

    let page = a
        .get(&theorem_page(&pool, &format!("{project}/{name}")).await)
        .await
        .body;
    assert!(
        page.contains("QED&#x27;s counted kernels do not check them again")
            || page.contains("QED&#39;s counted kernels do not check them again"),
        "{page}"
    );
    assert!(!page.contains("QED checked the library"));
    db.drop().await;
}
