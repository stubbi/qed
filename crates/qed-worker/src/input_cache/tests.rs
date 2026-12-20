//! What the worker binds into the identical-input cache's key, and what it records there.

use std::sync::Arc;

use async_trait::async_trait;
use qed_core::db::input_cache as cache;
use qed_core::db::jobs;
use qed_verify::env::Environment;
use qed_verify::local::{Command, Outcome};
use qed_verify::pipeline::Executor;
use qed_verify::spec::PairSpec;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::mpsc::Sender;
use uuid::Uuid;

use super::*;

/// An App whose database is never reached.
fn offline(root: &std::path::Path) -> App {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://localhost/unused")
        .unwrap();
    crate::testing::app(&pool, root, Arc::new(Steps), None, "M=4")
}

fn room_test(app: &App) -> (Environment, String) {
    let (env, _, reference_sha256) = &app.environments.by_id["room-test"];
    (env.clone(), reference_sha256.clone())
}

/// A change made to a copy of an environment or a kernel.
type Change<T> = Box<dyn Fn(&mut T)>;

/// Two replicas of one deployment agree; a setting that changes what a run does changes the key.
#[test]
fn settings_bind_what_a_run_does_and_not_which_replica_runs_it() {
    let config = |extra: &[(&str, &str)]| {
        let extra: Vec<(String, String)> = extra
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        crate::config::Config::from_env_values(|name| {
            extra
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
                .or_else(|| match name {
                    "DATABASE_URL" => Some("postgresql://localhost/unused".into()),
                    "QED_WORKER_ID" => Some("w".into()),
                    _ => None,
                })
        })
        .unwrap()
    };
    let base = settings(&config(&[]), None);
    let replica = settings(
        &config(&[
            ("QED_WORKER_ID", "another"),
            ("DATABASE_URL", "postgresql://elsewhere/qed"),
            ("QED_INTERACTIVE_RESERVED_RUNS", "2"),
            ("QED_ANALYSES_AT_ONCE", "7"),
        ]),
        None,
    );
    assert_eq!(base, replica);
    assert_ne!(base, settings(&config(&[("QED_SANDBOX", "none")]), None));
    for changed in [
        ("QED_ANALYSIS", "in-process"),
        ("QED_ANALYSIS_MEMORY_MIB", "512"),
        ("QED_STEP_MEMORY_BY_ENVIRONMENT", "off"),
    ] {
        assert_ne!(base, settings(&config(&[changed]), None), "{changed:?}");
    }
    assert_ne!(
        base,
        settings(&config(&[("QED_DEFAULT_ENVIRONMENT", "other")]), None)
    );
}

/// The prefix changes with the verifier, the environment, its kernels and policies, the
/// reference, the library replay set and what is asked; nothing else of an environment escapes it.
#[tokio::test]
async fn every_part_of_a_run_is_in_its_prefix() {
    let root = tempfile::tempdir().unwrap();
    let mut app = offline(root.path());
    let (env, reference) = room_test(&app);
    let source = Request::Source { course: false };
    let p = |app: &App, env: &Environment, reference: &str, replay, request| {
        prefix(app, env, reference, replay, request).unwrap()
    };
    let base = p(&app, &env, &reference, None, source);
    assert_eq!(base, p(&app, &env, &reference, None, source), "stable");
    // The policies that may refuse inputs are named with their versions.
    assert_eq!(
        verifier(&app)["refusal_policies"],
        json!([
            qed_core::refusal::INPUT_POLICY,
            qed_core::refusal::CAPTURE_POLICY
        ])
    );
    let mut seen = std::collections::BTreeSet::from([base.clone()]);
    let mut differs = |what: &str, prefix: String| assert!(seen.insert(prefix), "{what}");
    differs(
        "course",
        p(
            &app,
            &env,
            &reference,
            None,
            Request::Source { course: true },
        ),
    );
    differs("pair", p(&app, &env, &reference, None, Request::Pair));
    differs("reference", p(&app, &env, &"0".repeat(64), None, source));
    let replay = LibraryReplayRef {
        schema: "s".into(),
        set_sha256: "a".repeat(64),
        image: "i".into(),
        kernel_profile: "k".into(),
        kernels_sha256: "b".repeat(64),
        kernels: Default::default(),
        modules: 1,
        modules_sha256: "c".repeat(64),
    };
    differs(
        "library replay",
        p(&app, &env, &reference, Some(&replay), source),
    );
    let other_set = LibraryReplayRef {
        kernels_sha256: "d".repeat(64),
        ..replay.clone()
    };
    differs(
        "replay kernels",
        p(&app, &env, &reference, Some(&other_set), source),
    );

    // Every field of the environment, one at a time. A new field does not compile here until it
    // is changed below too.
    let kernel: qed_verify::env::KernelSpec = serde_json::from_value(json!({
        "name": "k", "input": "export", "argv": ["/bin/k", "{export}"], "from": "t",
        "version": "1", "counts": true, "note": ""}))
    .unwrap();
    let Environment {
        id: _,
        toolchain: _,
        toolchain_dir: _,
        lean_path: _,
        read_only: _,
        packages: _,
        packages_dir: _,
        roots: _,
        exporter: _,
        module_check: _,
        module_check_parts: _,
        reference: _,
        kernel_profile: _,
        kernels: _,
        comparator: _,
        images: _,
        step_timeout_secs: _,
    } = env.clone();
    let changes: Vec<(&str, Change<Environment>)> = vec![
        ("id", Box::new(|e| e.id = "other".into())),
        ("toolchain", Box::new(|e| e.toolchain = "other".into())),
        (
            "toolchain_dir",
            Box::new(|e| e.toolchain_dir = "/other".into()),
        ),
        ("lean_path", Box::new(|e| e.lean_path.push("/lib".into()))),
        ("read_only", Box::new(|e| e.read_only.push("/ro".into()))),
        (
            "packages",
            Box::new(|e| {
                e.packages.insert("mathlib".into(), "f".repeat(40));
            }),
        ),
        (
            "packages_dir",
            Box::new(|e| e.packages_dir = Some("/p".into())),
        ),
        ("roots", Box::new(|e| e.roots.push("Mathlib".into()))),
        (
            "exporter",
            Box::new(|e| e.exporter = "/other/export".into()),
        ),
        (
            "module_check",
            Box::new(|e| e.module_check = Some("/m".into())),
        ),
        (
            "module_check_parts",
            Box::new(|e| e.module_check_parts = true),
        ),
        (
            "reference",
            Box::new(|e| e.reference = "/other.json".into()),
        ),
        (
            "kernel_profile",
            Box::new(|e| e.kernel_profile = "other".into()),
        ),
        (
            "kernels",
            Box::new({
                let k = kernel.clone();
                move |e| e.kernels.push(k.clone())
            }),
        ),
        (
            "comparator",
            Box::new(|e| {
                e.comparator = Some(
                    serde_json::from_value(json!({"lake": "/lake",
                "toolchain_dir": "/t", "from": "t", "counts": false, "note": ""}))
                    .unwrap(),
                )
            }),
        ),
        (
            "images",
            Box::new(|e| {
                e.images.insert("verify".into(), "v@sha256:1".into());
            }),
        ),
        ("step_timeout_secs", Box::new(|e| e.step_timeout_secs += 1)),
    ];
    for (field, change) in &changes {
        let mut e = env.clone();
        change(&mut e);
        differs(field, p(&app, &e, &reference, None, source));
    }
    // A kernel's counted or advisory policy, its axiom policy and its arguments.
    let with_kernel = {
        let mut e = env.clone();
        e.kernels.push(kernel.clone());
        e
    };
    let kernel_changes: Vec<(&str, Change<qed_verify::env::KernelSpec>)> = vec![
        ("counts", Box::new(|k| k.counts = false)),
        (
            "standard_axioms_only",
            Box::new(|k| k.standard_axioms_only = true),
        ),
        ("argv", Box::new(|k| k.argv.push("--strict".into()))),
        ("version", Box::new(|k| k.version = "2".into())),
    ];
    for (field, change) in &kernel_changes {
        let mut e = with_kernel.clone();
        change(&mut e.kernels[0]);
        differs(field, p(&app, &e, &reference, None, source));
    }
    // The verifier: the verify image and the settings.
    app.config.verify_image = "verify@sha256:2".into();
    differs("verify image", p(&app, &env, &reference, None, source));
    app.config.keep_exports_up_to += 1;
    differs("settings", p(&app, &env, &reference, None, source));
}

/// A pair's input is every field of the pair but its request IDs and provenance, which no step
/// reads: a pair with another challenge is another key.
#[test]
fn a_pair_input_names_every_field_that_reaches_the_verifier() {
    let spec: PairSpec = serde_json::from_value(json!({
        "source": "s", "external_id": "e",
        "challenge": [{"module": "Challenge", "path": "Challenge.lean", "text": "theorem T : True := sorry"}],
        "solution": {"module": "QedSubmission", "path": "Solution.lean", "text": "theorem S : True := trivial"},
        "target": "T", "target_module": "Challenge", "candidates": ["S"]}))
    .unwrap();
    let fields: std::collections::BTreeSet<String> = serde_json::to_value(&spec)
        .unwrap()
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    let bound = [
        "challenge",
        "solution",
        "target",
        "target_module",
        "candidates",
        "style",
        "theorem_names",
    ];
    let provenance = ["source", "external_id", "origin"];
    let named: std::collections::BTreeSet<String> = bound
        .iter()
        .chain(&provenance)
        .map(|s| s.to_string())
        .collect();
    assert_eq!(
        fields, named,
        "a new pair field must join replay_input_sha256 or be shown to reach no step"
    );
    let digest = |s: &PairSpec| cache::pair_input(&s.replay_input_sha256().unwrap()).unwrap();
    let base = digest(&spec);
    let mut other = spec.clone();
    other.external_id = "another request".into();
    other.source = "another source".into();
    assert_eq!(digest(&other), base);
    let mut other = spec.clone();
    other.challenge[0]
        .text
        .push_str("\ntheorem U : True := trivial");
    assert_ne!(digest(&other), base);
    let mut other = spec.clone();
    other.candidates = vec!["S2".into()];
    assert_ne!(digest(&other), base);
    let mut other = spec.clone();
    other.target = "T2".into();
    assert_ne!(digest(&other), base);
}

/// The theorem `name : ∀ (x : Prop), x → x` as an export: the challenge states it as `T`, a
/// solution proves it as `S`.
fn identity(name: &str) -> String {
    let decl = r#"{"thm":{"name":3,"levelParams":[],"type":4,"value":6,"all":[3]}}"#;
    format!(
        r#"{{"meta":{{"exporter":{{"name":"lean4export","version":"3.1.0"}},"format":{{"version":"3.1.0"}},"lean":{{"githash":"x","version":"4.33.1"}}}}}}
{{"in":1,"str":{{"pre":0,"str":"x"}}}}
{{"in":2,"str":{{"pre":0,"str":"h"}}}}
{{"in":3,"str":{{"pre":0,"str":"{name}"}}}}
{{"ie":0,"sort":0}}
{{"ie":1,"bvar":0}}
{{"ie":2,"bvar":1}}
{{"ie":3,"forallE":{{"name":2,"type":1,"body":2,"binderInfo":"default"}}}}
{{"ie":4,"forallE":{{"name":1,"type":0,"body":3,"binderInfo":"default"}}}}
{{"ie":5,"lam":{{"name":2,"type":1,"body":1,"binderInfo":"default"}}}}
{{"ie":6,"lam":{{"name":1,"type":0,"body":5,"binderInfo":"default"}}}}
{decl}
"#
    )
}

/// Runs no process: each command writes what its step would, and a solution that says
/// `rejected` does not compile.
struct Steps;

#[async_trait]
impl Executor for Steps {
    async fn run(&self, cmd: Command, _log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
        let mut outcome = Outcome {
            exit_code: Some(0),
            ..Default::default()
        };
        if let Some(i) = cmd.argv.iter().position(|a| a == "-o") {
            let out = &cmd.argv[i + 1];
            std::fs::write(out, b"compiled")?;
            let solution: String = cmd
                .ro
                .iter()
                .find(|p| p.ends_with("in/solution"))
                .and_then(|p| std::fs::read_to_string(p.join("QedSubmission.lean")).ok())
                .unwrap_or_default();
            if out.ends_with("build/solution/out.olean") && solution.contains("rejected") {
                outcome.exit_code = Some(1);
            }
        }
        if let Some(p) = &cmd.stdout_to {
            let name = if p.ends_with("challenge.ndjson") {
                "T"
            } else {
                "S"
            };
            std::fs::write(p, identity(name))?;
        }
        Ok(outcome)
    }
    fn sandbox(&self) -> String {
        "test".into()
    }
    fn image(&self) -> String {
        "test".into()
    }
    fn host(&self) -> String {
        "test".into()
    }
}

/// A private pair of `owner` checked in `room-test`; returns the candidate and its spec.
async fn pair(pool: &PgPool, owner: Uuid, challenge: &str, solution: &str) -> (Uuid, PairSpec) {
    sqlx::query(
        "insert into sources (id, name, kind) values ('s', 's', 'library') on conflict do nothing",
    )
    .execute(pool)
    .await
    .unwrap();
    let id = Uuid::new_v4();
    let spec = json!({"kind": "pair", "source": "s", "external_id": id.to_string(),
        "challenge": [{"module": "Challenge", "path": "Challenge.lean",
            "text": format!("theorem T : ∀ (x : Prop), x → x := sorry\n-- {challenge}\n")}],
        "solution": {"module": "QedSubmission", "path": "Solution.lean",
            "text": format!("import Challenge\n-- {solution}\ntheorem S : ∀ (x : Prop), x → x := fun _ h => h\n")},
        "target": "T", "target_module": "Challenge", "candidates": ["S"]});
    sqlx::query(
        "insert into candidates (id, source_id, external_id, kind, owner_id, payload, state, visibility)
         values ($1, 's', $1::text, 'pair', $2, $3, 'queued', 'private')",
    )
    .bind(id)
    .bind(owner)
    .bind(json!({"environment": "room-test", "spec": spec}))
    .execute(pool)
    .await
    .unwrap();
    let mut spec = spec;
    spec.as_object_mut().unwrap().remove("kind");
    (id, serde_json::from_value(spec).unwrap())
}

/// Queue a verify job of `candidate`, claim it and run it, as the worker does.
async fn verify(app: &App, candidate: Uuid, via: &str) {
    jobs::enqueue(
        &app.pool,
        jobs::NewJob::new("verify", json!({"candidate": candidate, "via": via})),
    )
    .await
    .unwrap();
    let job = jobs::claim(
        &app.pool,
        "w",
        &["verify".to_string()],
        &["M".to_string()],
        60,
    )
    .await
    .unwrap()
    .expect("the job");
    crate::verify::run(app, &job).await.unwrap();
}

/// The verdicts of `candidate`, latest first, with their cache rows' keys and owner scopes.
async fn rows(pool: &PgPool, candidate: Uuid) -> Vec<(String, Option<String>, Option<String>)> {
    sqlx::query_as(
        "select v.result, c.key_sha256, c.owner_sha256 from verifications v
         left join input_cache c on c.verification_id = v.id
         where v.candidate_id = $1 order by v.finished_at desc, v.id desc",
    )
    .bind(candidate)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// The verifications of `candidate` with their cache rows' keys.
async fn keys(pool: &PgPool, candidate: Uuid) -> Vec<(Uuid, Option<String>)> {
    sqlx::query_as(
        "select v.id, c.key_sha256 from verifications v
         left join input_cache c on c.verification_id = v.id
         where v.candidate_id = $1",
    )
    .bind(candidate)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// A run records its verdict under the key the worker publishes for its route, for its owner
/// only; a later run of the same candidate (a sweep, which never answers from the cache) runs and
/// supersedes it; another challenge is another key.
#[tokio::test]
async fn a_run_records_its_verdict_under_the_published_key() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let app = crate::testing::app(&pool, root.path(), Arc::new(Steps), None, "M=4");
    publish(&app).await.unwrap();
    let routes: Value =
        sqlx::query_scalar("select routes from input_cache_workers where worker_id = 'w'")
            .fetch_one(&pool)
            .await
            .unwrap();
    for route in ["pair:room-test", "source:test", "course:test"] {
        assert!(routes[route].is_string(), "{route}: {routes}");
    }
    let mut conn = pool.acquire().await.unwrap();
    let pair_prefix = cache::current_prefix(&mut conn, "pair:room-test")
        .await
        .unwrap()
        .expect("one live worker");
    drop(conn);
    let owner: Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', 'a', 'a') returning id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let key = |spec: &PairSpec| {
        cache::key(
            &pair_prefix,
            &cache::pair_input(&spec.replay_input_sha256().unwrap()).unwrap(),
        )
        .unwrap()
    };

    let (proves, proves_spec) = pair(&pool, owner, "", "proves it").await;
    verify(&app, proves, "native").await;
    let k = key(&proves_spec);
    assert_eq!(
        rows(&pool, proves).await,
        vec![(
            "pass".to_string(),
            Some(k.clone()),
            Some(cache::owner_scope(owner, &k))
        )]
    );
    let (rejected, rejected_spec) = pair(&pool, owner, "", "rejected").await;
    verify(&app, rejected, "native").await;
    let k2 = key(&rejected_spec);
    assert_eq!(rows(&pool, rejected).await[0].0, "fail");
    assert_eq!(rows(&pool, rejected).await[0].1, Some(k2));

    // A sweep of the same candidate runs again, and its verdict replaces the first. Both runs may
    // end in the same second, so they are told apart by ID.
    let first = keys(&pool, proves).await;
    verify(&app, proves, "sweep").await;
    let after = keys(&pool, proves).await;
    assert_eq!(after.len(), 2, "the sweep ran");
    for (verification, key) in after {
        if first.iter().any(|(id, _)| *id == verification) {
            assert_eq!(key, None, "superseded");
        } else {
            assert_eq!(key, Some(k.clone()), "the sweep's verdict");
        }
    }

    // Another challenge, the same solution: another key.
    let (other, other_spec) = pair(&pool, owner, "another statement", "proves it").await;
    verify(&app, other, "native").await;
    assert_ne!(key(&other_spec), k);
    assert_eq!(rows(&pool, other).await[0].1, Some(key(&other_spec)));

    forget(&app).await;
    let workers: i64 = sqlx::query_scalar("select count(*) from input_cache_workers")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(workers, 0);
}

/// An unsealed passing attestation of a run in `env` with the reference table `reference`, as
/// this worker describes it.
fn attestation(env: &Environment, reference: &str) -> Attestation {
    let mut att: Attestation = serde_json::from_value(json!({
        "schema": qed_core::attestation::SCHEMA,
        "subject": {"kind": "pair", "source": "s", "external_id": "e", "inputs": [],
            "target": "T", "target_module": "Challenge", "candidates": []},
        "environment": {"id": "x", "toolchain": "test", "lean_githash": "", "packages": {},
            "images": {}, "tools": [], "verifier": "qed-verify", "verifier_sha256": "",
            "kernel_profile": "x"},
        "steps": [{"idx": 0, "name": "kernel:k", "kind": "kernel", "command": ["k"],
            "image": "local:abc", "sandbox": "bwrap", "started_at": "2026-12-19T10:00:00Z",
            "finished_at": "2026-12-19T10:00:01Z", "wall_ms": 1000, "cpu_ms": 900,
            "peak_memory_bytes": 1048576, "exit_code": 0, "signal": null, "verdict": "ok",
            "counts": true, "reason": "", "log": null, "outputs": {}}],
        "evidence": {"exports": [], "declarations": {"count": 0, "sha256": ""},
            "reference_constants": 0, "reference_sha256": ""},
        "claim": {"result": "pass", "reason": "", "axioms": [], "conditional": false,
            "kernels": {}, "comparisons": []},
        "run": {"runner": "qed", "operated_by": "qed", "run_id": "r",
            "started_at": "2026-12-19T10:00:00Z", "finished_at": "2026-12-19T10:00:02Z",
            "host": "local", "limits": {}},
        "attestation_sha256": ""
    }))
    .unwrap();
    att.environment.id = env.id.clone();
    att.environment.kernel_profile = env.kernel_profile.clone();
    att.environment.images = env.images.clone();
    att.environment.verifier_sha256 = binary_sha256();
    att.evidence.reference_sha256 = reference.to_string();
    att
}

/// An attestation that is not sealed, or that names another verifier or environment than the
/// worker's, gives no key.
#[tokio::test]
async fn only_an_attestation_of_this_worker_has_a_key() {
    let root = tempfile::tempdir().unwrap();
    let app = offline(root.path());
    let (env, reference) = room_test(&app);
    let spec: qed_verify::spec::Spec = serde_json::from_value(json!({"kind": "pair",
        "source": "s", "external_id": "e",
        "challenge": [{"module": "Challenge", "path": "Challenge.lean", "text": ""}],
        "solution": {"module": "QedSubmission", "path": "Solution.lean", "text": ""},
        "target": "T", "target_module": "Challenge"}))
    .unwrap();
    let att = attestation(&env, &reference);
    let sealed = att.clone().seal().unwrap();
    let key = run_key(&app, &spec, &env, &reference, false, &sealed).unwrap();
    assert!(key.is_some());
    assert_eq!(
        run_key(&app, &spec, &env, &reference, false, &att).unwrap(),
        None,
        "unsealed"
    );
    for change in [
        |a: &mut Attestation| a.environment.verifier_sha256 = "0".repeat(64),
        |a: &mut Attestation| a.environment.id = "other".into(),
        |a: &mut Attestation| a.environment.kernel_profile = "other".into(),
        |a: &mut Attestation| a.evidence.reference_sha256 = "0".repeat(64),
    ] {
        let mut a = att.clone();
        change(&mut a);
        let a = a.seal().unwrap();
        assert_eq!(
            run_key(&app, &spec, &env, &reference, false, &a).unwrap(),
            None
        );
    }
    // A worker that takes a library as given must not reuse a verdict under another basis.
    let given = &qed_core::library_basis::GIVEN[0];
    let mut other = att.clone();
    other.environment.library = qed_core::library_basis::LibraryRecord::of(
        given.environment,
        Some(&format!("library@sha256:{}", given.image_sha256)),
    );
    assert!(other.environment.library.is_some());
    assert!(matches!(
        other.clone().seal(),
        Err(qed_core::attestation::SealError::Library)
    ));
    other.environment.id = given.environment.into();
    other.environment.images.insert(
        "environment".into(),
        format!("library@sha256:{}", given.image_sha256),
    );
    let other = other.seal().unwrap();
    assert_eq!(
        run_key(&app, &spec, &env, &reference, false, &other).unwrap(),
        None
    );
    // The library replay set the run names is part of its key.
    let mut a = att.clone();
    a.library_replay = Some(LibraryReplayRef {
        schema: qed_core::library_replay::SET_SCHEMA.into(),
        set_sha256: "a".repeat(64),
        image: format!("library@sha256:{}", "d".repeat(64)),
        kernel_profile: "k".into(),
        kernels_sha256: "b".repeat(64),
        kernels: [("lean4lean".to_string(), "e".repeat(64))].into(),
        modules: 1,
        modules_sha256: "c".repeat(64),
    });
    let a = a.seal().unwrap();
    let replayed = run_key(&app, &spec, &env, &reference, false, &a).unwrap();
    assert!(replayed.is_some());
    assert_ne!(replayed, key);
}

/// A native source's verdict is recorded under the very key the site computes from the `source:`
/// route this worker publishes, so the next identical draft is answered from it. The run is the
/// attestation the pipeline would seal (no Lean here): its environment and spec are the ones
/// `verify::run` chooses for the draft.
#[tokio::test]
async fn a_source_run_answers_the_next_identical_draft() {
    use qed_core::db::native::{self, Reuse};
    const TOOLCHAIN: &str = "leanprover/lean4:v4.36.0";
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let mut app = crate::testing::app(&pool, root.path(), Arc::new(Steps), None, "M=4");
    app.environments = crate::testing::environments(&root.path().join("core"), "core", TOOLCHAIN);
    sqlx::query("insert into environments (id, toolchain) values ('core', $1)")
        .bind(TOOLCHAIN)
        .execute(&pool)
        .await
        .unwrap();
    publish(&app).await.unwrap();
    let token = format!("qed_{}", "a".repeat(64));
    native::issue_token(&pool, "alice", &qed_core::sha256_hex(token.as_bytes()))
        .await
        .unwrap();
    let alice = native::authenticate(&pool, &token).await.unwrap().unwrap();
    let revision = qed_source::Revision::new(
        TOOLCHAIN.into(),
        "theorem proof : True := trivial".into(),
        None,
    )
    .unwrap();
    let (draft, created) =
        native::enqueue_with(&pool, &alice, "research", &revision, Reuse::Allowed)
            .await
            .unwrap();
    assert!(created);
    assert!(
        native::draft(&pool, alice.id, draft)
            .await
            .unwrap()
            .reused_from
            .is_none()
    );

    // The environment and spec of the draft's run, as `verify::run` chooses them.
    let payload: Value = sqlx::query_scalar("select payload from candidates where id = $1")
        .bind(draft)
        .fetch_one(&pool)
        .await
        .unwrap();
    let spec: Spec = serde_json::from_value(payload["spec"].clone()).unwrap();
    let (env, _, reference) = app
        .environments
        .choose(
            &payload,
            Some(revision.toolchain()),
            app.config.default_environment.as_deref(),
        )
        .unwrap();
    let att = attestation(env, reference).seal().unwrap();
    let key = run_key(&app, &spec, env, reference, false, &att)
        .unwrap()
        .expect("a key");

    // What the site computes from the published route.
    let mut conn = pool.acquire().await.unwrap();
    let prefix = cache::current_prefix(&mut conn, &cache::source_route(TOOLCHAIN, false))
        .await
        .unwrap()
        .expect("one live worker");
    drop(conn);
    assert_eq!(
        key,
        cache::key(&prefix, &cache::source_input(revision.id()).unwrap()).unwrap()
    );

    // Recorded as the run's transaction records it: the next identical draft is answered.
    let mut tx = pool.begin().await.unwrap();
    let verification: Uuid = sqlx::query_scalar(
        "insert into verifications (candidate_id, verifier_version, started_at, finished_at,
                                    result, attestation, attestation_sha256)
         values ($1, 'test', now(), now(), 'pass', $2, $3) returning id",
    )
    .bind(draft)
    .bind(serde_json::to_value(&att).unwrap())
    .bind(&att.attestation_sha256)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    record(&mut tx, draft, verification, &att, Some(&key))
        .await
        .unwrap();
    sqlx::query("update candidates set state = 'verified' where id = $1")
        .bind(draft)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let (again, _) = native::enqueue_with(&pool, &alice, "teaching", &revision, Reuse::Allowed)
        .await
        .unwrap();
    let again = native::draft(&pool, alice.id, again).await.unwrap();
    assert_eq!(again.state, "verified");
    assert_eq!(
        again.reused_from.map(|r| r.verification_id),
        Some(verification)
    );
}

#[tokio::test]
async fn claims_pause_without_a_current_route_lease() {
    let root = tempfile::tempdir().unwrap();
    let mut app = offline(root.path());
    app.route_lease = Some(Mutex::new(None));
    assert!(app.verifier_paused());
    app.route_lease = Some(Mutex::new(Some(std::time::Instant::now() + PUBLISH_EVERY)));
    assert!(!app.verifier_paused());
    app.route_lease = Some(Mutex::new(Some(std::time::Instant::now())));
    assert!(app.verifier_paused());
}
