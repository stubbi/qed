//! The replay loop on a stand-in library, with shell scripts in place of `qed-modcheck` and the
//! counted kernels. Needs `DATABASE_URL`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use qed_core::db::library_replay as db;
use qed_verify::env::{Environment, KernelInput, KernelSpec, Reference};
use qed_verify::local::Sandbox;
use qed_verify::pipeline::LocalExecutor;

use super::*;

const IMAGE: &str = "ghcr.io/stubbi/qed-env@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
}

fn touch(p: &Path) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b"olean").unwrap();
}

/// A library of seven modules: the umbrella `Pkg`, which declares nothing, `Pkg.A` of the module
/// system in five parts, and `Pkg.B` with `Pkg.B.C` under it.
fn library(root: &Path) -> PathBuf {
    let lib = root.join("env/lib/lean");
    for m in [
        "Pkg", "Pkg/A", "Pkg/B", "Pkg/B/C", "Pkg/D", "Pkg/E", "Other",
    ] {
        touch(&lib.join(format!("{m}.olean")));
    }
    for part in qed_verify::library_replay::PARTS {
        touch(&lib.join(format!("Pkg/A{part}")));
    }
    lib
}

/// The stand-in tools. `qed-modcheck --report` reports what the files are and one constant per
/// module, none in `Pkg` unless `$root/umbrella-declares` exists. A kernel rejects the target named
/// in `$root/reject-<kernel>`, as Lean's kernel says so, and exits 1 on the target named in
/// `$root/crash-<kernel>` with an uncaught exception that is no verdict.
fn tools(root: &Path) {
    let tools = root.join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let r = root.display();
    script(
        &tools.join("qed-modcheck"),
        &format!(
            r#"[ "$1" = --report ] || exit 2
report=$2; shift 2
: > "$report"
for m in "$@"; do
  rel=$(printf '%s' "$m" | tr . /)
  f=${{LEAN_PATH%%:*}}/$rel
  [ -f "$f.olean" ] || exit 2
  if [ -f "$f.olean.private" ]; then parts=3; ms=true; else parts=1; ms=false; fi
  n=1
  if [ "$m" = Pkg ] && [ ! -e {r}/umbrella-declares ]; then n=0; fi
  printf '{{"module":"%s","parts":%s,"module_system":%s,"constants":%s}}\n' "$m" $parts $ms $n >> "$report"
done"#
        ),
    );
    for k in ["kernel-a", "kernel-b"] {
        script(
            &tools.join(k),
            &format!(
                r#"echo "$*" >> {r}/{k}.log
if [ -f {r}/reject-{k} ] && [ "$1" = "$(cat {r}/reject-{k})" ]; then
  echo "uncaught exception: while replaying declaration '$1.bad':"
  echo "(kernel) declaration type mismatch, '$1.bad' has type True but is expected to have type False"
  exit 1
fi
if [ -f {r}/crash-{k} ] && [ "$1" = "$(cat {r}/crash-{k})" ]; then
  echo "uncaught exception: failed to read file '$1.olean', invalid header"
  exit 1
fi
exit 0"#
            ),
        );
    }
}

fn environment(root: &Path) -> (Environment, Reference) {
    let tc = root.join("toolchain");
    std::fs::create_dir_all(tc.join("bin")).unwrap();
    std::fs::create_dir_all(tc.join("lib/lean")).unwrap();
    std::fs::write(tc.join("bin/lean"), "").unwrap();
    let lib = library(root);
    tools(root);
    let kernel = |name: &str, own: bool| KernelSpec {
        name: name.into(),
        input: KernelInput::Module,
        argv: vec![
            root.join("tools").join(name).display().to_string(),
            "{module}".into(),
        ],
        shared_module_imports: false,
        from: "stand-in".into(),
        version: "1".into(),
        counts: true,
        note: String::new(),
        toolchain_dir: None,
        standard_axioms_only: false,
        family: Some(name.into()),
        own,
    };
    let env = Environment {
        id: "v4.33.1-fc-test".into(),
        toolchain: "leanprover/lean4:v4.33.1".into(),
        toolchain_dir: tc,
        lean_path: vec![lib],
        read_only: vec![],
        packages: BTreeMap::from([("pkg".to_string(), "0".repeat(40))]),
        packages_dir: None,
        roots: vec![],
        exporter: root.join("tools/qed-modcheck"),
        module_check: Some(root.join("tools/qed-modcheck")),
        module_check_parts: true,
        reference: root.join("reference.json"),
        kernel_profile: "v4.33-module-replay+v4.36-advisory".into(),
        kernels: vec![kernel("kernel-a", true), kernel("kernel-b", false)],
        comparator: None,
        images: BTreeMap::from([("environment".to_string(), IMAGE.to_string())]),
        step_timeout_secs: 60,
    };
    let reference = Reference {
        toolchain: env.toolchain.clone(),
        lean_githash: "819816b".into(),
        export_sha256: String::new(),
        constants: BTreeMap::new(),
    };
    (env, reference)
}

/// An App on `pool` whose only environment is the stand-in library, replayed with `max` modules
/// per root.
async fn app(pool: &sqlx::PgPool, root: &Path, max: usize) -> (App, Arc<Runtime>) {
    app_with(pool, root, max, Arc::new(LocalExecutor::new(Sandbox::None))).await
}

async fn app_with(
    pool: &sqlx::PgPool,
    root: &Path,
    max: usize,
    executor: Arc<dyn qed_verify::pipeline::Executor>,
) -> (App, Arc<Runtime>) {
    app_tuned(pool, root, max, executor, ReplayTuning::default()).await
}

/// [`app_with`] with `QED_LIBRARY_REPLAY_MEMORY` and `QED_LIBRARY_REPLAY_RUNS` as `tuning` says.
async fn app_tuned(
    pool: &sqlx::PgPool,
    root: &Path,
    max: usize,
    executor: Arc<dyn qed_verify::pipeline::Executor>,
    tuning: ReplayTuning,
) -> (App, Arc<Runtime>) {
    let mut app = crate::testing::app(pool, root, executor, None, "M=1");
    let (env, reference) = environment(root);
    qed_core::db::registry::upsert_environment(
        pool,
        &qed_core::db::registry::EnvironmentRow {
            id: &env.id,
            toolchain: &env.toolchain,
            packages: &serde_json::to_value(&env.packages).unwrap(),
            image_digest: None,
            kernels: &serde_json::json!([]),
            kernel_profile: &env.kernel_profile,
            reference_sha256: "r",
        },
    )
    .await
    .unwrap();
    app.environments.by_id = BTreeMap::from([(env.id.clone(), (env, reference, "r".into()))]);
    app.library_identities = identities(&app.environments);
    let setting = LibraryReplaySetting::On {
        environment: "v4.33.1-fc-test".into(),
        library_image: IMAGE.into(),
        mode: Mode::PerModule,
        modules_per_root: max,
        tuning,
    };
    let rt = Runtime::load(&setting, &app.library_identities).expect("a runtime");
    app.library_replay = Some(rt.clone());
    (app, rt)
}

/// The runtime a worker that starts again with `rt`'s settings loads, as on a release.
fn restarted(app: &App, rt: &Runtime) -> Arc<Runtime> {
    let setting = LibraryReplaySetting::On {
        environment: rt.identity.environment.clone(),
        library_image: rt.identity.image.clone(),
        mode: rt.mode,
        modules_per_root: rt.modules_per_root,
        tuning: rt.tuning.clone(),
    };
    Runtime::load(&setting, &app.library_identities).expect("a runtime")
}

/// Claim what is due and run it, as the loop does, until nothing more is claimed. Returns how
/// many roots ran.
async fn run_all(app: &App, rt: &Runtime) -> usize {
    let mut ran = 0;
    loop {
        let n = next(app, rt).await;
        if n == 0 {
            return ran;
        }
        ran += n;
        assert!(ran < 100, "the loop ends");
    }
}

/// One pass of the loop: claim what is due, run those roots at once, and return how many ran.
async fn next(app: &App, rt: &Runtime) -> usize {
    let (_keep, cancel) = tokio::sync::watch::channel(false);
    let claimed = claim_due(app, rt, 0).await.unwrap();
    let n = claimed.len();
    let ran = futures::future::join_all(
        claimed
            .into_iter()
            .map(|c| run_claimed(app, rt, c, cancel.clone())),
    )
    .await;
    for r in ran {
        r.unwrap();
    }
    n
}

async fn states(pool: &sqlx::PgPool, rt: &Runtime) -> BTreeMap<String, String> {
    db::roots(
        pool,
        &rt.identity.image_sha256,
        &rt.identity.kernels_sha256,
        rt.tuning.most(),
    )
    .await
    .unwrap()
    .into_iter()
    .map(|r| (r.outcome.root, r.outcome.state))
    .collect()
}

#[tokio::test]
async fn a_library_replay_runs_every_root_once_and_seals_a_set() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let (app, rt) = app(&pool, t.path(), 3).await;
    let env = app.environments.by_id["v4.33.1-fc-test"].0.clone();
    assert_eq!(rt.identity.modules.len(), 7);
    assert_eq!(rt.reserved(), 1, "a planned replay holds one run's room");
    assert!(
        named_set(&app, &env).await.is_none(),
        "no set before the replay"
    );

    let ran = run_all(&app, &rt).await;
    assert_eq!(ran, rt.plan.len());
    let s = states(&pool, &rt).await;
    assert!(s.values().all(|v| v == "pass"), "{s:?}");
    assert!(
        s.contains_key("=Pkg"),
        "the umbrella is checked to declare nothing: {s:?}"
    );
    assert_eq!(rt.reserved(), 0, "a sealed replay holds no room");

    let r = named_set(&app, &env).await.expect("the run names the set");
    assert!(r.valid());
    assert_eq!(r.image, IMAGE);
    assert_eq!(r.modules, 7);
    assert_eq!(r.kernels, rt.identity.kernels.binaries());
    assert!(db::set_holds(&pool, &r).await.unwrap());
    // The set and every record are in the blob store under their digests.
    let blobs = t.path().join("blobs");
    let stored = |sha: &str| {
        walk(&blobs)
            .into_iter()
            .any(|p| p.to_string_lossy().ends_with(sha))
    };
    assert!(stored(&r.set_sha256));
    // Each kernel replayed each target once, in its own process.
    let a = std::fs::read_to_string(t.path().join("kernel-a.log")).unwrap();
    let mut targets: Vec<&str> = a.lines().collect();
    targets.sort();
    let mut planned: Vec<&str> = rt
        .plan
        .iter()
        .flat_map(|r| r.targets.iter().map(String::as_str))
        .collect();
    planned.sort();
    assert_eq!(targets, planned);
    assert!(!planned.contains(&"Pkg"), "the umbrella is no target");

    // Idempotent: nothing runs again.
    assert_eq!(run_all(&app, &rt).await, 0);
    let again = std::fs::read_to_string(t.path().join("kernel-a.log")).unwrap();
    assert_eq!(again, a);
    let record: serde_json::Value =
        sqlx::query_scalar("select record from library_replays where root = '=Pkg'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let names: Vec<&str> = record["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["check:library-parts", "check:modules"]);
    assert_eq!(record["constants"], 0);
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            if e.path().is_dir() {
                stack.push(e.path());
            } else {
                out.push(e.path());
            }
        }
    }
    out
}

#[tokio::test]
async fn a_rejected_root_stops_the_replay_and_no_run_lists() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("reject-kernel-b"), "Other").unwrap();
    let (app, rt) = app(&pool, t.path(), 3).await;
    let env = app.environments.by_id["v4.33.1-fc-test"].0.clone();
    run_all(&app, &rt).await;
    let s = states(&pool, &rt).await;
    let failed: Vec<&String> = s
        .iter()
        .filter(|(_, v)| *v == "fail")
        .map(|(k, _)| k)
        .collect();
    assert_eq!(failed.len(), 1, "{s:?}");
    assert!(named_set(&app, &env).await.is_none());
    assert_eq!(rt.reserved(), 0, "a failed replay runs nothing more");
    let reason: String =
        sqlx::query_scalar("select reason from library_replays where state = 'fail'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(reason.contains("kernel:kernel-b"), "{reason}");
    assert!(
        reason.contains("(kernel) declaration type mismatch"),
        "{reason}"
    );
}

/// A kernel that exits 1 without a kernel verdict, as Lean does on a file it could not read under
/// memory pressure, gives no verdict on the library: its root is a fault, tried again until its
/// attempts run out, and never a final fail.
#[tokio::test]
async fn a_kernel_that_exits_1_without_a_verdict_faults_its_root() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("crash-kernel-b"), "Other").unwrap();
    let (app, rt) = app(&pool, t.path(), 3).await;
    let env = app.environments.by_id["v4.33.1-fc-test"].0.clone();
    for _ in 0..db::MAX_ATTEMPTS {
        run_all(&app, &rt).await;
        sqlx::query("update library_replays set run_after = now() where state = 'fault'")
            .execute(&pool)
            .await
            .unwrap();
    }
    let s = states(&pool, &rt).await;
    assert!(!s.values().any(|v| v == "fail"), "{s:?}");
    let rows = db::roots(
        &pool,
        &rt.identity.image_sha256,
        &rt.identity.kernels_sha256,
        rt.tuning.most(),
    )
    .await
    .unwrap();
    let fault = rows
        .iter()
        .find(|r| r.outcome.state == "fault")
        .expect("a fault");
    assert_eq!(fault.attempts, db::MAX_ATTEMPTS);
    assert!(fault.outcome.modules.contains(&"Other".to_string()));
    let reason: String =
        sqlx::query_scalar("select reason from library_replays where state = 'fault'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(reason.contains("shows no kernel verdict"), "{reason}");
    assert!(named_set(&app, &env).await.is_none());
    // Each attempt ran the kernel again.
    let b = std::fs::read_to_string(t.path().join("kernel-b.log")).unwrap();
    let tried = b.lines().filter(|l| *l == "Other").count();
    assert_eq!(tried, db::MAX_ATTEMPTS as usize, "{b}");
}

#[tokio::test]
async fn a_module_with_some_parts_faults_its_root_until_attempts_run_out() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let (app, rt) = app(&pool, t.path(), 3).await;
    let env = app.environments.by_id["v4.33.1-fc-test"].0.clone();
    // The n12 shape: a private part beside a module that is not of the module system.
    touch(&env.lean_path[0].join("Pkg/D.olean.private"));
    for _ in 0..db::MAX_ATTEMPTS {
        run_all(&app, &rt).await;
        sqlx::query("update library_replays set run_after = now() where state = 'fault'")
            .execute(&pool)
            .await
            .unwrap();
    }
    let rows = db::roots(
        &pool,
        &rt.identity.image_sha256,
        &rt.identity.kernels_sha256,
        rt.tuning.most(),
    )
    .await
    .unwrap();
    let fault = rows
        .iter()
        .find(|r| r.outcome.state == "fault")
        .expect("a fault");
    assert_eq!(fault.attempts, db::MAX_ATTEMPTS);
    assert!(!fault.claimable);
    assert!(fault.outcome.modules.contains(&"Pkg.D".to_string()));
    let reason: String =
        sqlx::query_scalar("select reason from library_replays where state = 'fault'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(reason.contains(".olean.private"), "{reason}");
    assert!(named_set(&app, &env).await.is_none());
    assert_eq!(rt.reserved(), 0, "nothing is left that could run");
}

#[tokio::test]
async fn an_umbrella_that_declares_something_faults() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("umbrella-declares"), "").unwrap();
    let (app, rt) = app(&pool, t.path(), 3).await;
    run_all(&app, &rt).await;
    let s = states(&pool, &rt).await;
    assert_eq!(s["=Pkg"], "fault", "{s:?}");
    let reason: String =
        sqlx::query_scalar("select reason from library_replays where root = '=Pkg'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(reason.contains("declares 1 constants"), "{reason}");
}

#[tokio::test]
async fn a_running_root_keeps_its_jobs_and_a_stopped_worker_puts_it_back() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let (app, rt) = app(&pool, t.path(), 3).await;
    let root = &rt.plan[0];
    let sha = root.modules_sha256();
    let run_id = Uuid::new_v4();
    let row = db::Root {
        image_sha256: &rt.identity.image_sha256,
        kernels_sha256: &rt.identity.kernels_sha256,
        root: &root.root,
        modules_sha256: &sha,
        environment_id: &rt.identity.environment,
        kernel_profile: &rt.identity.kernels.kernel_profile,
        modules: &root.modules,
        mode: rt.mode.as_str(),
    };
    db::claim(&pool, &row, run_id, &app.config.worker_id, 60, u64::MAX)
        .await
        .unwrap()
        .unwrap();
    let running = crate::app::running_runs(&pool).await.unwrap();
    assert!(running.contains(&run_id.to_string()), "the reaper keeps it");
    // A worker that stops while a root runs puts it back without using the attempt.
    let (stop, cancel) = tokio::sync::watch::channel(false);
    stop.send(true).unwrap();
    let claim = db::Claim {
        attempt: 1,
        interruptions: 0,
    };
    run_root(&app, &rt, root, run_id, claim, cancel)
        .await
        .unwrap();
    let rows = db::roots(
        &pool,
        &rt.identity.image_sha256,
        &rt.identity.kernels_sha256,
        rt.tuning.most(),
    )
    .await
    .unwrap();
    let back = rows.iter().find(|r| r.outcome.root == root.root).unwrap();
    assert!(
        matches!(back.outcome.state.as_str(), "waiting" | "pass"),
        "{back:?}"
    );
    if back.outcome.state == "waiting" {
        assert_eq!(back.attempts, 0);
    }
    assert!(
        !crate::app::running_runs(&pool)
            .await
            .unwrap()
            .contains(&run_id.to_string())
    );
}

/// Once a planned root has faulted three times and cannot be split, no set can be sealed for
/// this plan: the replay is stuck. The verify jobs it held are let go at once, and the other roots
/// still run, so that one pass finds every root that does not pass. The run room goes once
/// nothing is left to run.
#[tokio::test]
async fn a_root_that_faults_for_good_lets_its_jobs_go_and_the_others_run() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let (app, rt) = app(&pool, t.path(), 3).await;
    assert!(rt.plan.len() > 1, "other roots are left");
    let root = &rt.plan[0];
    let sha = root.modules_sha256();
    for _ in 0..db::MAX_ATTEMPTS {
        let run_id = Uuid::new_v4();
        let row = db::Root {
            image_sha256: &rt.identity.image_sha256,
            kernels_sha256: &rt.identity.kernels_sha256,
            root: &root.root,
            modules_sha256: &sha,
            environment_id: &rt.identity.environment,
            kernel_profile: &rt.identity.kernels.kernel_profile,
            modules: &root.modules,
            mode: rt.mode.as_str(),
        };
        db::claim(&pool, &row, run_id, &app.config.worker_id, 60, u64::MAX)
            .await
            .unwrap()
            .unwrap();
        let record = serde_json::json!({"root": root.root, "result": "fault"});
        let record_sha = qed_core::canonical::sha256_of(&record).unwrap();
        assert!(
            db::finish(
                &pool,
                run_id,
                &app.config.worker_id,
                "fault",
                "time limit",
                &record_sha,
                &record
            )
            .await
            .unwrap()
        );
        sqlx::query("update library_replays set run_after = now()")
            .execute(&pool)
            .await
            .unwrap();
    }
    // A verify job of the environment, held while the replay was pending.
    sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
        .execute(&pool)
        .await
        .unwrap();
    let candidate: Uuid = sqlx::query_scalar(
        "insert into candidates (source_id, external_id, kind, payload, state)
         values ('s', 'e', 'pair', '{}', 'queued') returning id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let job: Uuid =
        sqlx::query_scalar("insert into jobs (kind, payload) values ('verify', $1) returning id")
            .bind(serde_json::json!({"candidate": candidate.to_string()}))
            .fetch_one(&pool)
            .await
            .unwrap();
    let claimed = qed_core::db::jobs::claim(
        &pool,
        &app.config.worker_id,
        &["verify".to_string()],
        &["M".to_string()],
        60,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(claimed.id, job);
    assert!(
        db::hold_job(&pool, job, &app.config.worker_id, &rt.identity.environment)
            .await
            .unwrap()
    );
    assert_eq!(rt.reserved(), 1);

    // The first pass lets the held job go and claims another root.
    let (_keep, cancel) = tokio::sync::watch::channel(false);
    let claimed = claim_due(&app, &rt, 0).await.unwrap();
    assert_eq!(claimed.len(), 1);
    assert_ne!(claimed[0].root.root, root.root);
    let env = app.environments.by_id["v4.33.1-fc-test"].0.clone();
    assert!(!rt.holds(&env), "no job waits for it");
    assert_eq!(rt.reserved(), 1, "the other roots keep their room");
    let due: bool = sqlx::query_scalar("select run_after <= now() from jobs where id = $1")
        .bind(job)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(due, "the held job is due at once");
    for c in claimed {
        run_claimed(&app, &rt, c, cancel.clone()).await.unwrap();
    }
    assert_eq!(run_all(&app, &rt).await, rt.plan.len() - 2);
    assert_eq!(rt.reserved(), 0, "nothing is left to run");
    let s = states(&pool, &rt).await;
    assert_eq!(s.len(), rt.plan.len());
    assert_eq!(s[&root.root], "fault");
    assert_eq!(
        s.values().filter(|v| *v == "pass").count(),
        rt.plan.len() - 1,
        "{s:?}"
    );
    assert!(named_set(&app, &env).await.is_none());
    let (state, stuck): (String, serde_json::Value) = sqlx::query_as(
        "select state, stuck from library_replay_plans where image_sha256 = $1 and kernels_sha256 = $2",
    )
    .bind(&rt.identity.image_sha256)
    .bind(&rt.identity.kernels_sha256)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(state, "stuck");
    assert_eq!(stuck[0]["root"], root.root.as_str(), "{stuck}");
    let why = stuck[0]["why"].as_str().unwrap();
    assert!(
        why.starts_with("faulted on each of its 3 attempts"),
        "{why}"
    );
}

/// Production's worker restarted every 10 to 60 minutes on 13 and 14 Dec 2026, and each restart
/// left the running root to the next worker. Restarts say nothing about a root: after three in a
/// row on the same root, the next worker still runs it, and the replay seals its set.
#[tokio::test]
async fn worker_restarts_during_a_root_do_not_end_the_replay() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let (app, rt) = app(&pool, t.path(), 3).await;
    let root = &rt.plan[0];
    let sha = root.modules_sha256();
    let row = db::Root {
        image_sha256: &rt.identity.image_sha256,
        kernels_sha256: &rt.identity.kernels_sha256,
        root: &root.root,
        modules_sha256: &sha,
        environment_id: &rt.identity.environment,
        kernel_profile: &rt.identity.kernels.kernel_profile,
        modules: &root.modules,
        mode: rt.mode.as_str(),
    };
    // Each stopped worker claimed the root and never renewed its lease again.
    for stopped in 0..db::MAX_ATTEMPTS {
        let worker = format!("stopped-{stopped}");
        assert!(
            db::claim(&pool, &row, Uuid::new_v4(), &worker, 60, u64::MAX)
                .await
                .unwrap()
                .is_some()
        );
        sqlx::query(
            "update library_replays set lease_expires_at = now() - interval '1 second'
             where state = 'running'",
        )
        .execute(&pool)
        .await
        .unwrap();
    }
    run_all(&app, &rt).await;
    let s = states(&pool, &rt).await;
    assert!(s.values().all(|v| v == "pass"), "{s:?}");
    let env = app.environments.by_id["v4.33.1-fc-test"].0.clone();
    assert!(named_set(&app, &env).await.is_some(), "the set is sealed");
    // The passing record says on which attempt it ran, and after how many cut-off runs.
    let record: serde_json::Value =
        sqlx::query_scalar("select record from library_replays where root = $1")
            .bind(&root.root)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(record["schema"], "qed.library-replay/v3");
    assert_eq!(
        record["memory_bytes"],
        10u64 << 30,
        "the first attempt's memory"
    );
    assert_eq!(record["attempt"], 1);
    assert_eq!(record["interruptions"], db::MAX_ATTEMPTS);
}

/// Runs each step locally, except `kernel-a`, whose retry with more memory than a step asks for
/// finds no room in the cluster.
struct NoRoomForRetry {
    local: LocalExecutor,
}

#[async_trait::async_trait]
impl qed_verify::pipeline::Executor for NoRoomForRetry {
    async fn run(
        &self,
        cmd: qed_verify::local::Command,
        log: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) -> anyhow::Result<qed_verify::local::Outcome> {
        if cmd.argv.iter().any(|a| a.ends_with("kernel-a")) {
            return Err(crate::room::NoRoom {
                retry_memory: cmd.retry_memory,
                ..crate::room::NoRoom::for_no_node(
                    "no node took the step's pod in time",
                    std::time::Duration::ZERO,
                )
            }
            .into());
        }
        self.local.run(cmd, log).await
    }

    fn sandbox(&self) -> String {
        self.local.sandbox()
    }

    fn image(&self) -> String {
        self.local.image()
    }

    fn host(&self) -> String {
        self.local.host()
    }
}

/// A root whose step ran out of the step memory and found no room for its retry with more would
/// repeat that without end. It goes back without using an attempt while it has interruptions
/// left; then the run ends with its record, a fault.
#[tokio::test]
async fn a_retry_without_room_puts_the_root_back_until_its_interruptions_are_used() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let executor = Arc::new(NoRoomForRetry {
        local: LocalExecutor::new(Sandbox::None),
    });
    let (app, rt) = app_with(&pool, t.path(), 3, executor).await;
    let root = &rt.plan[0];
    assert!(!root.targets.is_empty(), "its kernels run");
    let row = || {
        let pool = pool.clone();
        let name = root.root.clone();
        async move {
            sqlx::query_as::<_, (String, i32, i32)>(
                "select state, attempts, interruptions from library_replays where root = $1",
            )
            .bind(name)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(next(&app, &rt).await, 1);
    assert_eq!(row().await, ("waiting".to_string(), 0, 1));
    sqlx::query("update library_replays set interruptions = $1, run_after = now()")
        .bind(db::MAX_INTERRUPTIONS)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(next(&app, &rt).await, 1);
    assert_eq!(row().await, ("fault".to_string(), 1, db::MAX_INTERRUPTIONS));
    let reason: String = sqlx::query_scalar("select reason from library_replays where root = $1")
        .bind(&root.root)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(reason.contains("no node took the step's pod"), "{reason}");
}

/// Runs each step locally, except a kernel step of `kernel-a` that replays both `Other` and
/// `Pkg`: no node has room for the memory it asks for, as for a 20 GiB step on a pool whose nodes
/// have less free.
struct NoRoomForWhole {
    local: LocalExecutor,
}

#[async_trait::async_trait]
impl qed_verify::pipeline::Executor for NoRoomForWhole {
    async fn run(
        &self,
        cmd: qed_verify::local::Command,
        log: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) -> anyhow::Result<qed_verify::local::Outcome> {
        let names = |m: &str| cmd.argv.iter().any(|a| a == m);
        if cmd.argv.iter().any(|a| a.ends_with("/kernel-a")) && names("Other") && names("Pkg") {
            return Err(crate::room::NoRoom {
                retry_memory: cmd.memory,
                ..crate::room::NoRoom::for_no_node(
                    "no node took the step's pod in time",
                    std::time::Duration::ZERO,
                )
            }
            .into());
        }
        self.local.run(cmd, log).await
    }

    fn sandbox(&self) -> String {
        self.local.sandbox()
    }

    fn image(&self) -> String {
        self.local.image()
    }

    fn host(&self) -> String {
        self.local.host()
    }
}

/// A root whose attempt asks for more memory than any node has free waits for room as an
/// interruption. While it waits and no root ends for six hours, the replay has stalled and holds
/// no room for the queue. Once its interruptions are used, the attempt is a fault for want of
/// memory, the root is split into its halves, they pass, and the set is sealed.
#[tokio::test]
async fn a_root_the_cluster_has_no_room_for_is_split_after_its_interruptions() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let executor = Arc::new(NoRoomForWhole {
        local: LocalExecutor::new(Sandbox::None),
    });
    let tuning = ReplayTuning {
        memory: vec![10 << 30],
        runs: 1,
    };
    let (app, rt) = app_tuned(&pool, t.path(), 7, executor, tuning).await;
    assert_eq!(rt.plan.len(), 1);
    assert_eq!(rt.plan[0].root, "Other..Pkg");
    let row = || {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (String, i32, i32)>(
                "select state, attempts, interruptions from library_replays
                 where root = 'Other..Pkg'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(next(&app, &rt).await, 1);
    assert_eq!(row().await, ("waiting".to_string(), 0, 1));

    // Six hours on, nothing ended: the replay has stalled and leaves the queue its room.
    sqlx::query("update library_replays set created_at = now() - interval '7 hours'")
        .execute(&pool)
        .await
        .unwrap();
    *rt.floor.lock().unwrap() = chrono::Utc::now() - chrono::Duration::hours(7);
    assert!(
        claim_due(&app, &rt, 0).await.unwrap().is_empty(),
        "it waits"
    );
    assert_eq!(plan_row(&pool, &rt).await.0, "stalled");
    assert_eq!(rt.reserved(), 0);
    // A worker that starts again, as on a release, goes on with the clock of the plan written a
    // moment ago: the replay is still stalled.
    let again = restarted(&app, &rt);
    assert!(claim_due(&app, &again, 0).await.unwrap().is_empty());
    assert_eq!(plan_row(&pool, &rt).await.0, "stalled");
    assert_eq!(again.reserved(), 0);
    // One that starts after no worker wrote the plan for longer gives the replay six hours.
    sqlx::query("update library_replay_plans set updated_at = now() - interval '11 minutes'")
        .execute(&pool)
        .await
        .unwrap();
    let late = restarted(&app, &rt);
    assert!(claim_due(&app, &late, 0).await.unwrap().is_empty());
    assert_eq!(plan_row(&pool, &rt).await.0, "pending");
    assert_eq!(late.reserved(), 1);
    // The worker that runs on keeps its clock.
    assert!(claim_due(&app, &rt, 0).await.unwrap().is_empty());
    assert_eq!(plan_row(&pool, &rt).await.0, "stalled");

    sqlx::query("update library_replays set interruptions = $1, run_after = now()")
        .bind(db::MAX_INTERRUPTIONS)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(next(&app, &rt).await, 1);
    assert_eq!(row().await, ("fault".to_string(), 1, db::MAX_INTERRUPTIONS));
    let record: serde_json::Value =
        sqlx::query_scalar("select record from library_replays where root = 'Other..Pkg'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(record["refused_memory_bytes"], 10u64 << 30);
    assert!(
        record["refused_steps"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("kernel:kernel-a")),
        "{record}"
    );
    run_all(&app, &rt).await;
    let reason: String =
        sqlx::query_scalar("select reason from library_replay_splits where root = 'Other..Pkg'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        reason,
        "Other..Pkg found no room in the cluster for 10240 MiB on attempt 1; split into Other (1 \
         modules) and Pkg (6 modules)"
    );
    let env = app.environments.by_id["v4.33.1-fc-test"].0.clone();
    assert!(
        named_set(&app, &env).await.is_some(),
        "the halves seal the set"
    );
}

/// With more than one root at a time, a root whose lease ran out while this worker's task still
/// runs it is not claimed again by the same worker.
#[tokio::test]
async fn a_root_this_worker_still_runs_is_not_claimed_again() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let tuning = ReplayTuning {
        memory: vec![10 << 30],
        runs: 2,
    };
    let (app, rt) = app_tuned(
        &pool,
        t.path(),
        2,
        Arc::new(LocalExecutor::new(Sandbox::None)),
        tuning,
    )
    .await;
    assert!(rt.plan.len() >= 3);
    let (_keep, cancel) = tokio::sync::watch::channel(false);
    let mut first = claim_due(&app, &rt, 0).await.unwrap().into_iter();
    let held = first.next().unwrap();
    run_claimed(&app, &rt, first.next().unwrap(), cancel.clone())
        .await
        .unwrap();
    // The held root's lease ran out, as when its renewal failed for a while.
    sqlx::query(
        "update library_replays set lease_expires_at = now() - interval '1 second'
         where state = 'running'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let again = claim_due(&app, &rt, 1).await.unwrap();
    assert_eq!(again.len(), 1);
    assert_ne!(again[0].root.root, held.root.root);
    drop(again);
    drop(held);
}

/// An executor whose kernel steps panic, as a bug on QED's side would.
struct Panics {
    local: LocalExecutor,
}

#[async_trait::async_trait]
impl qed_verify::pipeline::Executor for Panics {
    async fn run(
        &self,
        cmd: qed_verify::local::Command,
        log: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) -> anyhow::Result<qed_verify::local::Outcome> {
        if cmd.argv.iter().any(|a| a.ends_with("/kernel-a")) {
            panic!("a bug in a kernel step");
        }
        self.local.run(cmd, log).await
    }

    fn sandbox(&self) -> String {
        self.local.sandbox()
    }

    fn image(&self) -> String {
        self.local.image()
    }

    fn host(&self) -> String {
        self.local.host()
    }
}

/// A panic in a root's task goes on up the replay loop, which the worker's supervision reads as a
/// failed loop and stops on (`health::first_panic`). The root's lease is renewed no more, so the
/// next worker takes the root over once the lease runs out.
#[tokio::test]
async fn a_panic_in_a_root_stops_the_loop_and_its_lease_runs_out() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let executor = Arc::new(Panics {
        local: LocalExecutor::new(Sandbox::None),
    });
    let (mut app, rt) = app_with(&pool, t.path(), 3, executor).await;
    // Renewed each second.
    app.config.lease_secs = 3;
    let app = Arc::new(app);
    let (_stop, stop_rx) = tokio::sync::watch::channel(false);
    let (_cancel, cancel_rx) = tokio::sync::watch::channel(false);
    let replay = tokio::spawn(replay_loop(app.clone(), rt.clone(), stop_rx, cancel_rx));
    let ended = tokio::time::timeout(Duration::from_secs(60), replay)
        .await
        .expect("the loop ends");
    let panic = ended.expect_err("the loop panicked");
    assert!(panic.is_panic());
    assert_eq!(
        crate::health::panic_message(&*panic.into_panic()),
        "a bug in a kernel step"
    );
    let lease = || {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>(
                "select max(lease_expires_at) from library_replays where state = 'running'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    // A renewal sent as the task ended has landed by now.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = lease().await;
    assert!(before.is_some(), "the root that panicked is still running");
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(lease().await, before, "no one renews the lease");
}

/// A step's command, the memory it asks for, and the memory it may run with once more.
type Asked = (Vec<String>, Option<u64>, Option<u64>);

/// Runs each step locally and keeps the memory it asks for and may run with once more.
struct RetryMemories {
    local: LocalExecutor,
    seen: std::sync::Mutex<Vec<Asked>>,
}

#[async_trait::async_trait]
impl qed_verify::pipeline::Executor for RetryMemories {
    async fn run(
        &self,
        cmd: qed_verify::local::Command,
        log: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) -> anyhow::Result<qed_verify::local::Outcome> {
        self.seen
            .lock()
            .unwrap()
            .push((cmd.argv.clone(), cmd.memory, cmd.retry_memory));
        self.local.run(cmd, log).await
    }

    fn sandbox(&self) -> String {
        self.local.sandbox()
    }

    fn image(&self) -> String {
        self.local.image()
    }

    fn host(&self) -> String {
        self.local.host()
    }
}

/// A root's module check and kernel steps ask for the memory of the root's attempt (ADR 0048,
/// decision 2): every step the executor runs for a root on its first attempt asks for the first
/// amount of `QED_LIBRARY_REPLAY_MEMORY`.
#[tokio::test]
async fn a_roots_steps_ask_for_their_attempts_memory() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let executor = Arc::new(RetryMemories {
        local: LocalExecutor::new(Sandbox::None),
        seen: Default::default(),
    });
    let (app, rt) = app_with(&pool, t.path(), 3, executor.clone()).await;
    run_all(&app, &rt).await;
    let s = states(&pool, &rt).await;
    assert!(s.values().all(|v| v == "pass"), "{s:?}");
    let seen = executor.seen.lock().unwrap();
    let ran = |tool: &str| {
        seen.iter()
            .filter(|(argv, _, _)| argv.iter().any(|a| a.ends_with(tool)))
            .count()
    };
    assert_eq!(ran("qed-modcheck"), rt.plan.len());
    assert!(ran("kernel-a") > 0 && ran("kernel-b") > 0, "{seen:?}");
    for (argv, memory, more) in seen.iter() {
        assert_eq!(*memory, Some(10 << 30), "{argv:?}");
        assert_eq!(*more, Some(10 << 30), "{argv:?}");
    }
    assert_eq!(
        ReplayTuning::default().memory,
        [10 << 30, 16 << 30, 20 << 30]
    );
}

/// A root's run cut off because its worker was told to stop (a deploy, SIGTERM) is put back
/// without a record. It counts as an interruption, so the root's passing record says so. From the
/// round-2 security review of stubbi/qed#279.
#[tokio::test]
async fn a_record_counts_a_run_cut_off_by_a_stopping_worker() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let (app, rt) = app(&pool, t.path(), 3).await;
    let root = &rt.plan[0];
    let sha = root.modules_sha256();
    let row = db::Root {
        image_sha256: &rt.identity.image_sha256,
        kernels_sha256: &rt.identity.kernels_sha256,
        root: &root.root,
        modules_sha256: &sha,
        environment_id: &rt.identity.environment,
        kernel_profile: &rt.identity.kernels.kernel_profile,
        modules: &root.modules,
        mode: rt.mode.as_str(),
    };
    let run_id = Uuid::new_v4();
    let claim = db::claim(&pool, &row, run_id, &app.config.worker_id, 60, u64::MAX)
        .await
        .unwrap()
        .unwrap();
    let (stop, cancel) = tokio::sync::watch::channel(false);
    stop.send(true).unwrap();
    run_root(&app, &rt, root, run_id, claim, cancel)
        .await
        .unwrap();
    let state: String = sqlx::query_scalar("select state from library_replays where root = $1")
        .bind(&root.root)
        .fetch_one(&pool)
        .await
        .unwrap();
    if state == "pass" {
        // The root finished before the stop reached it; nothing was cut off.
        return;
    }
    assert_eq!(state, "waiting", "the run was cut off");
    sqlx::query("update library_replays set run_after = now() where state = 'waiting'")
        .execute(&pool)
        .await
        .unwrap();
    run_all(&app, &rt).await;
    let record: serde_json::Value =
        sqlx::query_scalar("select record from library_replays where root = $1")
            .bind(&root.root)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(record["result"], "pass");
    assert_eq!(
        record["interruptions"], 1,
        "one run of the root was cut off when its worker stopped"
    );
    assert_eq!(record["attempt"], 1);
}

/// Runs each step locally, except a kernel step of `kernel-a` that replays `heavy`: it runs out
/// of memory while it asks for less than `need` bytes, as `FormalConjectures.ErdosProblems.«231»`
/// did under gVisor. Keeps the memory each such step asked for.
struct Heavy {
    local: LocalExecutor,
    heavy: &'static str,
    need: u64,
    asked: std::sync::Mutex<Vec<u64>>,
}

#[async_trait::async_trait]
impl qed_verify::pipeline::Executor for Heavy {
    async fn run(
        &self,
        cmd: qed_verify::local::Command,
        log: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) -> anyhow::Result<qed_verify::local::Outcome> {
        let kernel_a = cmd.argv.iter().any(|a| a.ends_with("/kernel-a"));
        if kernel_a && cmd.argv.iter().any(|a| a == self.heavy) {
            let memory = cmd.memory.unwrap_or(0);
            self.asked.lock().unwrap().push(memory);
            if memory < self.need {
                return Ok(qed_verify::local::Outcome {
                    exit_code: None,
                    signal: Some(9),
                    out_of_memory: Some(memory),
                    ..Default::default()
                });
            }
        }
        self.local.run(cmd, log).await
    }

    fn sandbox(&self) -> String {
        self.local.sandbox()
    }

    fn image(&self) -> String {
        self.local.image()
    }

    fn host(&self) -> String {
        self.local.host()
    }
}

fn heavy(target: &'static str, need: u64) -> Arc<Heavy> {
    Arc::new(Heavy {
        local: LocalExecutor::new(Sandbox::None),
        heavy: target,
        need,
        asked: Default::default(),
    })
}

/// Make every fault claimable now, past its backoff.
async fn past_backoff(pool: &sqlx::PgPool) {
    sqlx::query("update library_replays set run_after = now() where state = 'fault'")
        .execute(pool)
        .await
        .unwrap();
}

/// The replay's plan row: its state, roots, splits and stuck roots.
async fn plan_row(pool: &sqlx::PgPool, rt: &Runtime) -> (String, i32, i32, serde_json::Value) {
    sqlx::query_as(
        "select state, roots, split, stuck from library_replay_plans
         where image_sha256 = $1 and kernels_sha256 = $2",
    )
    .bind(&rt.identity.image_sha256)
    .bind(&rt.identity.kernels_sha256)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A root that ran out of memory on its first attempt asks for more on its second
/// (`QED_LIBRARY_REPLAY_MEMORY`, 10, 16 and 20 GiB by default), passes, and the set is sealed.
#[tokio::test]
async fn each_attempt_of_a_root_asks_for_more_memory() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let executor = heavy("Other", 13 << 30);
    let (app, rt) = app_with(&pool, t.path(), 3, executor.clone()).await;
    let env = app.environments.by_id["v4.33.1-fc-test"].0.clone();
    for _ in 0..db::MAX_ATTEMPTS {
        run_all(&app, &rt).await;
        past_backoff(&pool).await;
    }
    assert_eq!(*executor.asked.lock().unwrap(), [10 << 30, 16 << 30]);
    let s = states(&pool, &rt).await;
    assert!(s.values().all(|v| v == "pass"), "{s:?}");
    assert!(named_set(&app, &env).await.is_some());
    let record: serde_json::Value =
        sqlx::query_scalar("select record from library_replays where 'Other' = any(modules)")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(record["attempt"], 2);
    assert_eq!(record["memory_bytes"], 16u64 << 30);
    let previous: Option<String> = sqlx::query_scalar(
        "select previous_record_sha256 from library_replays where 'Other' = any(modules)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(previous.is_some(), "the fault before is kept by its digest");
}

/// A root of several targets that ran out of memory with all an attempt may have is split into
/// its halves, which run on their own. The half that passes counts toward the set; the module that
/// still runs out of memory on each attempt is stuck, with the reason, and only it.
#[tokio::test]
async fn a_root_out_of_memory_is_split_until_one_module_is_left() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let executor = heavy("Other", u64::MAX);
    let tuning = ReplayTuning {
        memory: vec![10 << 30],
        runs: 1,
    };
    let (app, rt) = app_tuned(&pool, t.path(), 7, executor.clone(), tuning).await;
    assert_eq!(rt.plan.len(), 1);
    let whole = rt.plan[0].clone();
    assert_eq!(whole.root, "Other..Pkg");
    for _ in 0..=db::MAX_ATTEMPTS {
        run_all(&app, &rt).await;
        past_backoff(&pool).await;
    }
    // One attempt of the whole root at the most memory, then three of `Other` alone.
    assert_eq!(
        executor.asked.lock().unwrap().len(),
        1 + db::MAX_ATTEMPTS as usize
    );
    let s = states(&pool, &rt).await;
    assert_eq!(
        s,
        BTreeMap::from([
            ("Other".to_string(), "fault".to_string()),
            ("Other..Pkg".to_string(), "fault".to_string()),
            ("Pkg".to_string(), "pass".to_string()),
        ])
    );
    let reason: String =
        sqlx::query_scalar("select reason from library_replay_splits where root = 'Other..Pkg'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        reason,
        "Other..Pkg ran out of memory with 10240 MiB on attempt 1; split into Other (1 modules) \
         and Pkg (6 modules)"
    );
    let (state, roots, split, stuck) = plan_row(&pool, &rt).await;
    assert_eq!((state.as_str(), roots, split), ("stuck", 2, 1));
    assert_eq!(stuck.as_array().unwrap().len(), 1, "{stuck}");
    assert_eq!(stuck[0]["root"], "Other");
    assert_eq!(
        stuck[0]["why"],
        "faulted on each of its 3 attempts, the last with 10240 MiB; its one module cannot be split"
    );
    assert_eq!(rt.reserved(), 0);
    let env = app.environments.by_id["v4.33.1-fc-test"].0.clone();
    assert!(!rt.holds(&env));
    assert!(named_set(&app, &env).await.is_none());

    // Once `Other` passes under the same key, its row and `Pkg`'s cover the image, and the set
    // is sealed although the whole root stays a fault.
    sqlx::query("update library_replays set attempts = 2, run_after = now() where root = 'Other'")
        .execute(&pool)
        .await
        .unwrap();
    let passes = Arc::new(Heavy {
        local: LocalExecutor::new(Sandbox::None),
        heavy: "Other",
        need: 0,
        asked: Default::default(),
    });
    let (app, rt) = app_tuned(&pool, t.path(), 7, passes, ReplayTuning::default()).await;
    assert_eq!(run_all(&app, &rt).await, 1);
    let r = named_set(&app, &env).await.expect("a set");
    assert_eq!(r.modules, 7);
    assert_eq!(states(&pool, &rt).await["Other..Pkg"], "fault");
    assert_eq!(plan_row(&pool, &rt).await.0, "sealed");
}

/// A module stuck for want of memory at the most an attempt could have runs once more, under the
/// same key, when `QED_LIBRARY_REPLAY_MEMORY` gives an attempt more. It passes with it, the set is
/// sealed, and its record names the fourth attempt and its memory.
#[tokio::test]
async fn a_root_stuck_for_memory_runs_again_when_an_attempt_may_have_more() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let executor = heavy("Other", 13 << 30);
    let ten = ReplayTuning {
        memory: vec![10 << 30],
        runs: 1,
    };
    let (app, rt) = app_tuned(&pool, t.path(), 7, executor.clone(), ten.clone()).await;
    for _ in 0..=db::MAX_ATTEMPTS {
        run_all(&app, &rt).await;
        past_backoff(&pool).await;
    }
    assert_eq!(states(&pool, &rt).await["Other"], "fault");
    assert_eq!(plan_row(&pool, &rt).await.0, "stuck");
    let env = app.environments.by_id["v4.33.1-fc-test"].0.clone();
    assert!(!rt.holds(&env));

    // A worker with the same memory runs nothing more.
    let (app, rt) = app_tuned(&pool, t.path(), 7, executor.clone(), ten.clone()).await;
    assert_eq!(run_all(&app, &rt).await, 0);
    assert_eq!(plan_row(&pool, &rt).await.0, "stuck");
    let other = |pool: sqlx::PgPool| async move {
        sqlx::query_as::<_, (String, i32, i32, Option<i64>)>(
            "select state, attempts, reopened, reopened_from_bytes from library_replays
             where root = 'Other'",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
    };

    // Once a worker whose attempts may have more gave `Other` one more attempt, a worker under
    // the old setting, or a lower one, does not use it up: with mixed settings that would give the
    // root one attempt at the old memory after another. It lists `Other` as stuck, waiting for an
    // attempt with more memory, so it holds no jobs and keeps no room for it.
    let sha: String =
        sqlx::query_scalar("select modules_sha256 from library_replays where root = 'Other'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let id = &rt.identity;
    assert!(
        db::reopen(
            &pool,
            &id.image_sha256,
            &id.kernels_sha256,
            "Other",
            &sha,
            10 << 30
        )
        .await
        .unwrap()
    );
    assert!(
        !db::reopen(
            &pool,
            &id.image_sha256,
            &id.kernels_sha256,
            "Other",
            &sha,
            10 << 30
        )
        .await
        .unwrap(),
        "a root with an attempt left is not given another"
    );
    let eight = ReplayTuning {
        memory: vec![8 << 30],
        runs: 1,
    };
    for (tuning, most) in [(ten.clone(), 10240), (eight, 8192)] {
        let (app, rt) = app_tuned(&pool, t.path(), 7, executor.clone(), tuning).await;
        assert_eq!(run_all(&app, &rt).await, 0);
        assert_eq!(
            other(pool.clone()).await,
            ("fault".into(), 3, 1, Some(10 << 30))
        );
        let (state, _, _, stuck) = plan_row(&pool, &rt).await;
        assert_eq!(state, "stuck");
        assert_eq!(
            stuck[0]["why"],
            format!(
                "waits for an attempt with more than 10240 MiB, the memory of the attempt after \
                 which it got one more; an attempt of this worker may have {most} MiB"
            )
        );
        assert!(!rt.holds(&env));
        assert_eq!(rt.reserved(), 0);
    }

    // A worker whose attempts may have 12 GiB runs it, at 12 GiB, which `Other` does not fit.
    // That worker and the old one then leave it stuck: each rise gives one attempt.
    let twelve = ReplayTuning {
        memory: vec![10 << 30, 12 << 30],
        runs: 1,
    };
    let (app, rt) = app_tuned(&pool, t.path(), 7, executor.clone(), twelve).await;
    assert_eq!(run_all(&app, &rt).await, 1);
    assert_eq!(executor.asked.lock().unwrap().last(), Some(&(12 << 30)));
    assert_eq!(
        other(pool.clone()).await,
        ("fault".into(), 4, 1, Some(10 << 30))
    );
    past_backoff(&pool).await;
    assert_eq!(run_all(&app, &rt).await, 0);
    assert_eq!(plan_row(&pool, &rt).await.0, "stuck");
    let (app, rt) = app_tuned(&pool, t.path(), 7, executor.clone(), ten).await;
    assert_eq!(run_all(&app, &rt).await, 0);
    assert_eq!(other(pool.clone()).await.2, 1);

    // A worker whose attempts may have 16 GiB gives `Other` one more attempt, at 16 GiB.
    let more = ReplayTuning {
        memory: vec![10 << 30, 16 << 30],
        runs: 1,
    };
    let (app, rt) = app_tuned(&pool, t.path(), 7, executor.clone(), more.clone()).await;
    assert_eq!(run_all(&app, &rt).await, 1);
    assert_eq!(executor.asked.lock().unwrap().last(), Some(&(16 << 30)));
    assert_eq!(states(&pool, &rt).await["Other"], "pass");
    assert_eq!(plan_row(&pool, &rt).await.0, "sealed");
    assert!(named_set(&app, &env).await.is_some());
    let (record, attempts, reopened, from): (serde_json::Value, i32, i32, Option<i64>) =
        sqlx::query_as(
            "select record, attempts, reopened, reopened_from_bytes from library_replays
             where root = 'Other'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!((attempts, reopened, from), (5, 2, Some(12 << 30)));
    assert_eq!(record["attempt"], 5);
    assert_eq!(record["memory_bytes"], 16u64 << 30);
    assert_eq!(run_all(&app, &rt).await, 0);
}

/// Runs each step locally after a pause, so that roots overlap.
struct Slow {
    local: LocalExecutor,
}

#[async_trait::async_trait]
impl qed_verify::pipeline::Executor for Slow {
    async fn run(
        &self,
        cmd: qed_verify::local::Command,
        log: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) -> anyhow::Result<qed_verify::local::Outcome> {
        tokio::time::sleep(Duration::from_millis(300)).await;
        self.local.run(cmd, log).await
    }

    fn sandbox(&self) -> String {
        self.local.sandbox()
    }

    fn image(&self) -> String {
        self.local.image()
    }

    fn host(&self) -> String {
        self.local.host()
    }
}

/// `QED_LIBRARY_REPLAY_RUNS` roots run at once, never more, and the replay keeps a run's room
/// for each root that runs or could run, up to that many.
#[tokio::test]
async fn up_to_the_set_number_of_roots_run_at_once() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let tuning = ReplayTuning {
        memory: vec![10 << 30],
        runs: 3,
    };
    let (app, rt) = app_tuned(
        &pool,
        t.path(),
        2,
        Arc::new(LocalExecutor::new(Sandbox::None)),
        tuning,
    )
    .await;
    let roots = rt.plan.len();
    assert!(roots >= 4, "{roots}");
    assert_eq!(rt.reserved(), 3, "before the first look, all it may use");
    let (_keep, cancel) = tokio::sync::watch::channel(false);
    let first = claim_due(&app, &rt, 0).await.unwrap();
    assert_eq!(first.len(), 3);
    assert_eq!(rt.reserved(), 3);
    // Three run: nothing more is claimed, by this worker or by one that counts only the rows.
    assert!(claim_due(&app, &rt, 3).await.unwrap().is_empty());
    assert!(claim_due(&app, &rt, 0).await.unwrap().is_empty());
    let count = |state: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>("select count(*) from library_replays where state = $1")
                .bind(state)
                .fetch_one(&pool)
                .await
                .unwrap() as usize
        }
    };
    assert_eq!(count("running").await, 3);
    let mut first = first.into_iter();
    run_claimed(&app, &rt, first.next().unwrap(), cancel.clone())
        .await
        .unwrap();
    assert_eq!(claim_due(&app, &rt, 2).await.unwrap().len(), 1);
    assert_eq!(count("running").await, 3);
    // The workers of the other claims stopped: the room follows the roots left.
    drop(first);
    sqlx::query(
        "update library_replays set lease_expires_at = now() - interval '1 second'
         where state = 'running'",
    )
    .execute(&pool)
    .await
    .unwrap();
    loop {
        let left = roots - count("pass").await;
        let claimed = claim_due(&app, &rt, 0).await.unwrap();
        if claimed.is_empty() {
            assert_eq!(left, 0);
            break;
        }
        assert_eq!(rt.reserved() as usize, left.min(3), "{left} roots left");
        assert_eq!(claimed.len(), left.min(3));
        for c in claimed {
            run_claimed(&app, &rt, c, cancel.clone()).await.unwrap();
        }
    }
    assert_eq!(rt.reserved(), 0, "a sealed replay holds no room");
    assert!(rt.sealed.load(Ordering::SeqCst));
}

/// The loop itself, on roots that take a while: at most `QED_LIBRARY_REPLAY_RUNS` rows run at any
/// time, that many do, and the set is sealed. On `stop` the loop returns.
#[tokio::test]
async fn the_loop_runs_roots_side_by_side() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let tuning = ReplayTuning {
        memory: vec![10 << 30],
        runs: 2,
    };
    let executor = Arc::new(Slow {
        local: LocalExecutor::new(Sandbox::None),
    });
    let (app, rt) = app_tuned(&pool, t.path(), 2, executor, tuning).await;
    assert!(rt.plan.len() >= 4);
    let app = Arc::new(app);
    let (stop, stop_rx) = tokio::sync::watch::channel(false);
    let (_cancel, cancel_rx) = tokio::sync::watch::channel(false);
    let replay = tokio::spawn(replay_loop(app.clone(), rt.clone(), stop_rx, cancel_rx));
    let mut most = 0;
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    while !rt.sealed.load(Ordering::SeqCst) {
        assert!(std::time::Instant::now() < deadline, "the replay ends");
        let running: i64 =
            sqlx::query_scalar("select count(*) from library_replays where state = 'running'")
                .fetch_one(&pool)
                .await
                .unwrap();
        most = most.max(running);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(30), replay)
        .await
        .expect("the loop returns on stop")
        .unwrap();
    assert_eq!(most, 2, "two roots ran side by side, never more");
    let s = states(&pool, &rt).await;
    assert!(s.values().all(|v| v == "pass"), "{s:?}");
}

/// A row as `db::roots` reads it, for the survey of a plan.
fn row(root: &Root, state: &str, attempts: i32, record: Option<serde_json::Value>) -> db::RootRow {
    let at = chrono::Utc::now();
    db::RootRow {
        outcome: qed_core::library_replay::RootOutcome {
            root: root.root.clone(),
            modules_sha256: root.modules_sha256(),
            modules: root.modules.clone(),
            state: state.into(),
            record_sha256: None,
        },
        attempts,
        reopened: 0,
        reopened_from_bytes: None,
        interruptions: 0,
        claimable: state == "fault" && attempts < db::MAX_ATTEMPTS,
        live: state == "running",
        room_waits: 0,
        fault_record: if state == "fault" { record } else { None },
        created_at: at,
        finished_at: (state != "running").then_some(at),
    }
}

/// A root's record whose kernel step ended as `how` says, asking `memory` GiB.
fn fault_record(how: &str, memory: u64) -> serde_json::Value {
    let mut step = serde_json::json!({"name": "kernel:kernel-a", "verdict": "fault",
        "exit_code": null, "signal": null, "reason": "", "outputs": {}});
    match how {
        "memory" => step["outputs"]["out_of_memory_limit_bytes"] = (memory << 30).into(),
        "128" => step["exit_code"] = 128.into(),
        "time" => step["reason"] = "time limit: the step did not finish within 1800s".into(),
        _ => step["exit_code"] = 1.into(),
    }
    serde_json::json!({"schema": "qed.library-replay/v3", "memory_bytes": memory << 30,
        "steps": [step]})
}

fn runtime(plan: Vec<Root>) -> Runtime {
    let rt = Runtime::pending_for(&environment(tempfile::tempdir().unwrap().path()).0);
    let rt = Arc::try_unwrap(rt).unwrap();
    Runtime { plan, ..rt }
}

/// Which faults split a root: only one for want of memory or time, of a root of several targets,
/// with no attempt left, at the most memory, or at a time limit. Every other fault with no
/// attempt left is stuck, with why.
#[test]
fn a_survey_splits_only_roots_that_ran_out_of_memory_or_time() {
    let modules: Vec<String> = ["A", "B", "C", "D", "D.X"].map(String::from).to_vec();
    let whole = split(&modules, 10).remove(0);
    assert_eq!(whole.targets, ["A", "B", "C", "D"]);
    let one = split(&modules, 2)
        .into_iter()
        .find(|r| r.targets == ["D"])
        .unwrap();
    let rt = runtime(vec![whole.clone()]);
    let none = BTreeSet::new();
    let survey_of = |rt: &Runtime, rows: Vec<db::RootRow>| survey(rt, &rows, &none);
    // Out of memory at 20 GiB, the most, on the third attempt: split.
    for how in ["memory", "128", "time"] {
        let s = survey_of(
            &rt,
            vec![row(&whole, "fault", 3, Some(fault_record(how, 20)))],
        );
        assert_eq!(s.to_split.len(), 1, "{how}");
        assert!(s.stuck.is_empty() && s.due.is_empty());
        assert_eq!(s.runnable, 1);
    }
    // Out of memory at 10 GiB on the first attempt: tried again, not split.
    let s = survey_of(
        &rt,
        vec![row(&whole, "fault", 1, Some(fault_record("memory", 10)))],
    );
    assert!(s.to_split.is_empty());
    assert_eq!(s.due.len(), 1);
    // A time limit is not lifted by more memory: split at once.
    let s = survey_of(
        &rt,
        vec![row(&whole, "fault", 1, Some(fault_record("time", 10)))],
    );
    assert_eq!(s.to_split.len(), 1);
    assert!(
        s.to_split[0].1.contains("reached its time limit"),
        "{:?}",
        s.to_split
    );
    // Exit 1 without a verdict, three times: stuck, not split.
    let s = survey_of(
        &rt,
        vec![row(&whole, "fault", 3, Some(fault_record("1", 20)))],
    );
    assert!(s.to_split.is_empty());
    assert_eq!(s.stuck.len(), 1);
    assert_eq!(
        s.stuck[0]["why"],
        "faulted on each of its 3 attempts, the last with 20480 MiB; it did not end for want of \
         memory or time, so it is not split"
    );
    assert_eq!(state_of(&s, false, chrono::Utc::now()), "stuck");
    // A fail under the key from another plan (another bound or mode) stops this one too, and the
    // rows of another plan do not start this plan's clock.
    let s = survey_of(&rt, vec![row(&one, "fail", 1, None)]);
    assert!(s.failed);
    assert_eq!(s.started_at, None);
    // A refused attempt at the most memory splits too: the cluster has no node for it.
    let mut refused = fault_record("other", 10);
    refused["refused_memory_bytes"] = (20u64 << 30).into();
    refused["refused_steps"] = serde_json::json!(["kernel:kernel-a"]);
    refused["memory_bytes"] = (20u64 << 30).into();
    let s = survey_of(&rt, vec![row(&whole, "fault", 1, Some(refused))]);
    assert_eq!(s.to_split.len(), 1);
    assert!(
        s.to_split[0]
            .1
            .contains("found no room in the cluster for 20480 MiB on attempt 1"),
        "{:?}",
        s.to_split
    );
    // A root of one target with modules under it cannot be split.
    let rt = runtime(vec![one.clone()]);
    let s = survey_of(
        &rt,
        vec![row(&one, "fault", 3, Some(fault_record("memory", 20)))],
    );
    assert!(s.to_split.is_empty());
    assert_eq!(
        s.stuck[0]["why"],
        "faulted on each of its 3 attempts, the last with 20480 MiB; its one target replays \
         every module under it, so it cannot be split"
    );
    // A split root is replaced by its halves, which have no rows yet.
    let rt = runtime(vec![whole.clone()]);
    let split = BTreeSet::from([(whole.root.clone(), whole.modules_sha256())]);
    let rows = vec![row(&whole, "fault", 3, Some(fault_record("memory", 20)))];
    let s = survey(&rt, &rows, &split);
    assert!(s.to_split.is_empty());
    assert_eq!(s.roots.len(), 2);
    assert_eq!(s.due.len(), 2);
    assert_eq!(s.states.get("planned"), Some(&2));
    assert_eq!(
        s.states.get("fault"),
        None,
        "the split root is no root of the plan"
    );
}

/// A root that faulted for want of memory on each of its attempts and cannot be split runs once
/// more when an attempt may have more memory than its last had; any other such fault stays stuck.
#[test]
fn a_survey_gives_a_root_stuck_for_memory_one_more_attempt_with_more() {
    let modules: Vec<String> = ["A", "B"].map(String::from).to_vec();
    let one = split(&modules, 1).remove(0);
    assert_eq!((one.root.as_str(), one.modules.len()), ("A", 1));
    let rt = runtime(vec![one.clone()]);
    let none = BTreeSet::new();
    let more = ReplayTuning {
        memory: vec![10 << 30, 16 << 30, 28 << 30],
        runs: 1,
    };
    let raised = Runtime {
        tuning: more.clone(),
        ..runtime(vec![one.clone()])
    };
    for how in ["memory", "128"] {
        let rows = vec![row(&one, "fault", 3, Some(fault_record(how, 20)))];
        // At the most memory (20 GiB by default): stuck.
        let s = survey(&rt, &rows, &none);
        assert!(s.to_reopen.is_empty(), "{how}");
        assert_eq!(s.stuck.len(), 1, "{how}");
        assert_eq!(state_of(&s, false, chrono::Utc::now()), "stuck");
        // Once an attempt may have 28 GiB: one more attempt, and the replay still holds its jobs.
        let s = survey(&raised, &rows, &none);
        assert!(s.stuck.is_empty(), "{how}");
        assert_eq!(s.to_reopen.len(), 1, "{how}");
        assert_eq!(s.to_reopen[0].1, 20 << 30);
        assert_eq!(
            s.to_reopen[0].2,
            "A faulted for want of memory on attempt 3 with 20480 MiB; an attempt may now have \
             28672 MiB, so it runs once more"
        );
        assert_eq!((s.left, s.runnable), (1, 1));
        assert_eq!(state_of(&s, false, chrono::Utc::now()), "pending");
    }
    // A fault more memory does not lift stays stuck, however much an attempt may have.
    for how in ["time", "1"] {
        let rows = vec![row(&one, "fault", 3, Some(fault_record(how, 20)))];
        let s = survey(&raised, &rows, &none);
        assert!(s.to_reopen.is_empty(), "{how}");
        assert_eq!(s.stuck.len(), 1, "{how}");
    }
    // A root given one more attempt that this worker may not claim (`db::claim`), as after the
    // most was lowered again, is stuck until a worker whose attempts may have more claims it: it
    // holds no jobs and keeps no room, whether it faulted, waits for room, or its worker stopped.
    let now = chrono::Utc::now();
    for (state, attempts) in [("fault", 3), ("waiting", 3), ("running", 4)] {
        let mut given = row(&one, state, attempts, Some(fault_record("memory", 28)));
        given.reopened = 1;
        given.reopened_from_bytes = Some(28 << 30);
        given.claimable = false;
        given.live = false;
        assert_eq!(waits_for_memory(&given, 29 << 30), None, "{state}");
        for (worker, most) in [(&rt, 20480), (&raised, 28672)] {
            let s = survey(worker, std::slice::from_ref(&given), &none);
            assert!(s.to_reopen.is_empty() && s.due.is_empty(), "{state}");
            assert_eq!((s.left, s.runnable, s.live), (0, 0, 0), "{state}");
            assert_eq!(
                s.stuck[0]["why"],
                format!(
                    "waits for an attempt with more than 28672 MiB, the memory of the attempt \
                     after which it got one more; an attempt of this worker may have {most} MiB"
                ),
                "{state}"
            );
            assert_eq!(state_of(&s, false, now), "stuck", "{state}");
            assert_eq!(reserve_of(&s, false, now, 4), 0, "{state}");
        }
        if state == "running" {
            given.live = true;
            assert_eq!(waits_for_memory(&given, 20 << 30), None, "a live run");
        }
    }
    // A reopened root that faults again at the most is stuck, with its four attempts.
    let mut again = row(&one, "fault", 4, Some(fault_record("memory", 28)));
    again.reopened = 1;
    again.reopened_from_bytes = Some(20 << 30);
    let s = survey(&raised, &[again], &none);
    assert!(s.to_reopen.is_empty());
    assert_eq!(
        s.stuck[0]["why"],
        "faulted on each of its 4 attempts, the last with 28672 MiB; its one module cannot be split"
    );
    // A root with attempts left waits for them, at the memory of each.
    let s = survey(
        &raised,
        &[row(&one, "fault", 2, Some(fault_record("memory", 16)))],
        &none,
    );
    assert!(s.to_reopen.is_empty() && s.stuck.is_empty());
    assert_eq!(s.due.len(), 1);
    assert_eq!(more.memory_for(4), 28 << 30);
}

/// A replay with roots left in which no root ended for six hours has stalled: its jobs no longer
/// wait. A sealed set, a failure and a stuck root say more, in that order.
#[test]
fn a_replay_in_which_no_root_ends_for_six_hours_has_stalled() {
    let now = chrono::Utc::now();
    let ago = |h: i64| Some(now - chrono::Duration::hours(h));
    let mut s = Survey {
        left: 3,
        started_at: ago(30),
        progress_at: ago(1),
        ..Default::default()
    };
    assert_eq!(state_of(&s, false, now), "pending");
    s.progress_at = ago(7);
    assert_eq!(state_of(&s, false, now), "stalled");
    s.progress_at = None;
    assert_eq!(
        state_of(&s, false, now),
        "stalled",
        "nothing ended since it began"
    );
    // A worker that began or last wrote a record within six hours gives the replay that long.
    s.floor = ago(1);
    assert_eq!(state_of(&s, false, now), "pending");
    s.floor = None;
    s.started_at = ago(2);
    assert_eq!(state_of(&s, false, now), "pending");
    s.stuck.push(serde_json::json!({"root": "A"}));
    assert_eq!(state_of(&s, false, now), "stuck");
    s.failed = true;
    assert_eq!(state_of(&s, false, now), "failed");
    assert_eq!(state_of(&s, true, now), "sealed");
    assert_eq!(state_of(&Survey::default(), false, now), "pending");
}

/// A worker's stall clock goes on from the plan a worker wrote within ten minutes with the same
/// settings, and begins at its start otherwise.
#[test]
fn a_worker_that_starts_while_the_plan_is_in_use_keeps_its_clock() {
    let env = environment(tempfile::tempdir().unwrap().path()).0;
    let rt = Runtime::pending_for(&env);
    let now = chrono::Utc::now();
    let ago = |m: i64| now - chrono::Duration::minutes(m);
    let plan = db::PlanClock {
        mode: rt.mode.as_str().into(),
        modules_per_root: rt.modules_per_root as i32,
        updated_at: ago(2),
        started_at: Some(ago(600)),
        progress_at: Some(ago(420)),
    };
    assert_eq!(clock_from(Some(&plan), &rt, now), ago(420));
    let started = db::PlanClock {
        progress_at: None,
        ..plan.clone()
    };
    assert_eq!(clock_from(Some(&started), &rt, now), ago(600));
    let away = db::PlanClock {
        updated_at: ago(11),
        ..plan.clone()
    };
    assert_eq!(clock_from(Some(&away), &rt, now), now, "a long stop");
    let other = db::PlanClock {
        modules_per_root: rt.modules_per_root as i32 + 1,
        ..plan.clone()
    };
    assert_eq!(clock_from(Some(&other), &rt, now), now, "another plan");
    assert_eq!(clock_from(None, &rt, now), now);
}

/// The room the replay keeps: a run for each root that runs or could run, up to the runs at once;
/// only the roots that run once no root ended for six hours, whether or not a root is stuck; none
/// once sealed or failed.
#[test]
fn a_replay_that_ended_nothing_for_six_hours_keeps_room_only_for_its_running_roots() {
    let now = chrono::Utc::now();
    let ago = |h: i64| Some(now - chrono::Duration::hours(h));
    let mut s = Survey {
        left: 5,
        runnable: 5,
        live: 1,
        started_at: ago(30),
        progress_at: ago(1),
        ..Default::default()
    };
    assert_eq!(reserve_of(&s, false, now, 3), 3);
    s.stuck.push(serde_json::json!({"root": "A"}));
    assert_eq!(state_of(&s, false, now), "stuck");
    assert_eq!(reserve_of(&s, false, now, 3), 3, "the others still run");
    s.progress_at = ago(7);
    assert_eq!(state_of(&s, false, now), "stuck");
    assert_eq!(
        reserve_of(&s, false, now, 3),
        1,
        "stuck and idle: the running root only"
    );
    s.stuck.clear();
    assert_eq!(state_of(&s, false, now), "stalled");
    assert_eq!(reserve_of(&s, false, now, 3), 1);
    s.floor = ago(2);
    assert_eq!(
        reserve_of(&s, false, now, 3),
        3,
        "a worker that began within six hours"
    );
    assert_eq!(reserve_of(&s, true, now, 3), 0);
    s.failed = true;
    assert_eq!(reserve_of(&s, false, now, 3), 0);
}

/// The two gauges are in the worker's registry once a replay is loaded.
#[test]
fn the_replay_gauges_are_registered() {
    LazyLock::force(&STUCK);
    LazyLock::force(&PENDING_SECONDS);
    for gauge in [STUCK.clone(), PENDING_SECONDS.clone()] {
        assert!(
            crate::metrics::REGISTRY.register(Box::new(gauge)).is_err(),
            "registered already"
        );
    }
}
